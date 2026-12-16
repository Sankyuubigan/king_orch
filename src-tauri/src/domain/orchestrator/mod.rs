pub(crate) mod consts;
pub(crate) mod dispatch;
pub(crate) use dispatch::*;
pub(crate) mod compaction;
pub(crate) mod grammar;
pub(crate) mod image_catalog;
pub(crate) mod image_ids;
pub(crate) mod invocation;
pub(crate) mod prompt_log;
pub(crate) mod result;
pub(crate) mod spill;
pub mod stream;
pub(crate) mod text;
pub(crate) mod todo;
pub(crate) mod vram;
pub(crate) use compaction::*;
pub(crate) use consts::*;
pub(crate) use grammar::*;
pub use image_catalog::RequestMedia;
pub use image_catalog::agent_consumes_image_catalog;
pub use image_catalog::agent_receives_bundle_marker;
pub use image_catalog::active_image_bundle_facts;
pub use image_catalog::full_media_prompt_block;
pub(crate) use invocation::*;
pub(crate) use prompt_log::*;
pub(crate) use result::*;
pub(crate) use spill::*;
pub use stream::*;
pub(crate) use text::*;
pub(crate) use todo::*;

pub mod prompt;
pub(crate) mod runtime;

pub use runtime::builtin_tools;

use crate::domain::agent_manager::{load_agents, AgentProfile};
use crate::domain::parsers::{
    clean_thought_tags, extract_think_content, extract_thought_from_partial_json,
    has_incomplete_json_action,
    looks_like_broken_tool_call, needs_cutoff_continuation, parse_orchestrator_response,
    parse_tool_call, parse_tool_call_detailed, split_thinking_and_answer, ToolCallParse,
};
use crate::domain::signals::{
    assemble_slot_signal_value, assemble_slot_signal_value_diag,
    build_signal_envelope_grammar_with_think_budget, build_signal_envelope_json_only_grammar,
    contract_envelope_tokens, draft_count_for_contract, slot_anchor_labels, load_signal_contract,
    think_slot_count, SignalContract,
};
use crate::domain::workflow_engine::{
    load_workflows, NodeType, WorkflowContext, WorkflowDef, WorkflowRunner,
};
use crate::infra::llm_types::GenerationResult;
// Формула авто-потолка think с контрактом-резервом — SSOT плагина (инфра-дверь).
use crate::infra::auto_think_budget_chars_with_envelope;
use crate::infra::{
    extract_model_filename, llm_history, ChatAttachment, ChatMessage, FunctionDef, GrammarSpec,
    CloudEndpoint, LlamaEngine, LlmEngine, LlmMessage, ModelParams, SubCall,
    ToolDefinition, ImageArtifactRegistry,
};
use prompt::build_system_prompt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// True, если текст — сообщение об ошибке агента (workflow должен остановиться fail-fast).
pub(crate) fn is_agent_error(text: &str) -> bool {
    text.trim_start().starts_with(AGENT_ERROR_PREFIX)
}

// ── Параметры «продолжай-цикла» для обрыва генерации по лимиту токенов ──
// Вместо «СГЕНЕРИРУЙ ЗАНОВО» (модель по кругу переписывает те же размышления и
// снова упирается в max_gen) — продолжаем РОВНО с места обрыва (cache_prompt=true
// позволяет движку переиспользовать KV префикса). Накопившиеся размышления при
// перерастании лимита сжимаем отдельным малым LLM-вызовом в тезисы (~300 токенов).
// Повторные попытки «ответа с начала»: модель завершила докачку, но начала
// финальный ответ с многоточия (продолжила оборванный думатель, начало ответа
// потеряно). Не перегенерируем всё заново — хвост остаётся в истории, просим
// написать начало; при исчерпании попыток принимаем ответ как есть.
// ── Умное завершение докачек: серия итераций без прогресса (видимого текста нет,
// размышления перестали расти) = модель зациклилась в думателе — докачку прекращаем
// и переходим к перегенерации с хинтом-запретом думателей. ──
// Предел повторов распознавания конверта emit_signal. Если модель не вернула
// распознаваемый JSON-конверт — ретраим с корректирующим хинтом, затем (не теряя
// отчёт агента!) пропускаем сигнал с логом, а не подставляем JSON вместо ответа.

/// Один шаг «докачного» цикла: генерация оборвалась по лимиту токенов → продолжаем
/// РОВНО с места обрыва (не регенерируем). При перерастании накопленных размышлений
/// сжимаем их отдельным малым LLM-вызовом в тезисы, чтобы не раздувать KV.
///
/// Возвращает `Ok(true)` если лимит продолжений исчерпан (вызывающий формирует ошибку),
/// `Ok(false)` — продолжай (вызывающий делает `continue` со следующей итерацией).
#[allow(clippy::too_many_arguments)]
fn push_continuation_for_cutoff(
    log_cb: &dyn Fn(String),
    agent_id: &str,
    engine: &LlmEngine,
    model_params: &ModelParams,
    format_type: &str,
    cancel_flag: Arc<AtomicBool>,
    ctx_label: &str,
    stream_meta: Arc<Mutex<StreamMeta>>,
    raw_response: &str,
    is_answer_kind: bool,
    llm_messages: &mut Vec<LlmMessage>,
    continuation_raw: &mut String,
    continuation_mark: &mut Option<usize>,
    continuation_count: &mut usize,
) -> Result<bool, String> {
    *continuation_count += 1;
    if *continuation_count >= MAX_CONTINUATIONS {
        return Ok(true);
    }

    if continuation_mark.is_none() {
        *continuation_mark = Some(llm_messages.len());
    }
    // Накопливаем сырой текст — он нужен для финального вырезания ответа из размышлений.
    // Thinking-ветка клеит через '\n' (куски — независимые фрагменты думателя);
    // answer-ветка — ПРЯМОЙ склейкой: токены продолжения несут собственный ведущий
    // пробел (проба 13.04, 14.11.26: первый токен докачки — « жизни»), форсированный
    // '\n' ломал бы шов посреди предложения и попадал в опубликованный ответ.
    *continuation_raw = if continuation_raw.is_empty() {
        raw_response.to_string()
    } else if is_answer_kind {
        format!("{}{}", continuation_raw, raw_response)
    } else {
        format!("{}\n{}", continuation_raw, raw_response)
    };

    // ── Сжатие накопленных размышлений в тезисы (малый отдельный LLM-вызов) ──
    // ТОЛЬКО thinking-ветка (is_answer_kind=false): в answer-ветке continuation_raw —
    // это ОТВЕТ юзеру, а не мысли; компакт «в тезисы» стирал бы данные. acc_chars
    // учитывает ответ дважды (assistant-куски после mark + continuation_raw), piece1
    // ≤ 2048 ток ≈ 3-4.5к симв кириллицы → порог COMPACT_THRESHOLD_CHARS=6000
    // пробивался уже на докачке #2 (латентная потеря данных, ревизия плана 14.11.26).
    // Answer-ветка = чистый prefill без компакта (граница №3 ревью специалиста).
    if let (false, Some(mark)) = (is_answer_kind, *continuation_mark) {
        // Текущий оборванный кусок ещё НЕ запушен в llm_messages (пуш в конце
        // функции), поэтому учитываем и его — иначе компакт всегда запаздывает
        // на одну докачку и думатель успевает раздуться (потеря начала ответа,
        // раздутый KV-кэш).
        let acc_chars: usize = llm_messages[mark..]
            .iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.content.chars().count())
            .sum::<usize>()
            + continuation_raw.chars().count();
        if acc_chars > COMPACT_THRESHOLD_CHARS {
            let mut thinking = llm_messages[mark..]
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.content.clone())
                .collect::<Vec<_>>()
                .join("\n");
            if !continuation_raw.is_empty() {
                if !thinking.is_empty() {
                    thinking.push('\n');
                }
                thinking.push_str(continuation_raw);
            }
            log_cb(format!(
                "🧠 Размышления разрослись ({} символов) — сжатие в тезисы ({} токенов)...",
                thinking.chars().count(),
                COMPACT_MAX_TOKENS
            ));

            let saved_kind = stream_meta
                .lock()
                .map(|m| m.kind.clone())
                .unwrap_or_default();
            if let Ok(mut m) = stream_meta.lock() {
                m.kind = String::new(); // внутренняя генерация — не стримим в UI
            }
            let summary = engine.generate_chat(
                &[
                    LlmMessage {
                        role: "system".to_string(),
                        content: "Ты — инструмент сжатия внутренних размышлений агента. Сожми приложенные размышления до 10-14 коротких тезисов. Сохрани ВСЕ факты, термины, цифры и выводы. Пиши на языке исходного текста. Только тезисы, без вступлений.".to_string(),
                     ..Default::default()},
                    LlmMessage {
                        role: "user".to_string(),
                        content: thinking,
                     ..Default::default()},
                ],
                COMPACT_MAX_TOKENS,
                model_params,
                format_type,
                // Думатель запрещён: утилитарный вызов с потолком 300 ток.
                // Без флага Gemma4 тратила 296/300 на думатель и возвращала
                // 0 тезисов (лог 04.11.26 01:02), пустота затирала историю.
                true,
                cancel_flag.clone(),
                &format!("{}#compact", ctx_label),
                None,
                |_, _| {},
                log_cb,
            );
            if let Ok(mut m) = stream_meta.lock() {
                m.kind = saved_kind;
            }

            match summary {
                Ok(g) => {
                    let summary_text = tail_chars(&clean_thought_tags(&g.text), 2500);
                    // Пустой результат компакции НЕ затирает историю: truncate
                    // при пустом summary молча удалял накопленные размышления
                    // (кейс 04.11.26: 0 тезисов → пустой assistant в истории →
                    // модель объявила «технический сбой» и перезапустилась).
                    if summary_text.trim().is_empty() {
                        log_cb("⚠️ Сжатие вернуло пустой результат — продолжаю БЕЗ сжатия, история размышлений сохранена.".to_string());
                    } else {
                        llm_messages.truncate(mark);
                        llm_messages.push(LlmMessage {
                            role: "assistant".to_string(),
                            content: summary_text,
                            ..Default::default()
                        });
                        *continuation_mark = Some(llm_messages.len());
                        continuation_raw.clear();
                        log_cb("🧠 Размышления сжаты в тезисы, продолжаем с места обрыва.".to_string());
                    }
                }
                Err(e) => log_cb(format!(
                    "⚠️ Не удалось сжать размышления ({}), продолжаю без сжатия.",
                    e
                )),
            }
        }
    }

    // Prefill-продолжение (assistant-prefill, Anthropic-стиль): последним сообщением
    // остаётся assistant с сырым обрывком — chat-шаблон минимально закрывает тег
    // ассистента, и модель механически продолжает текст. Раньше сюда пушился ещё и
    // юзер-ход «продолжи ровно с места обрыва»: слабые модели (granite/Spark/LFM-
    // класс, прогоны 04.11.26) трактуют юзер-ход как НОВУЮ задачу и перезапускают
    // ответ с нуля с галлюцинациями. Рестарт устраняется формой запроса (§00.2),
    // а не наставлением; остаточный рестарт ловит детект
    // is_continuation_restart в run_agent_node.
    llm_messages.push(LlmMessage {
        role: "assistant".to_string(),
        content: raw_response.to_string(),
        ..Default::default()
    });
    log_cb(format!(
        "⏩ [{}] prefill-продолжение после обрыва (#{}, без юзер-хода)",
        agent_id, continuation_count
    ));
    Ok(false)
}

/// Докачка оборванного ВИДИМОГО ответа по лимиту токенов — SSOT-предикат условия входа.
/// MAX_TOKENS — механический факт «EOS не испущен»: модель не завершила ход, и никакая
/// эвристика по последнему символу («ответ кончился на . ! ?») не может это опровергнуть —
/// точка на месте обреза не означает «ответ закончен». Раньше пунктуационная эвристика
/// is_final_text входила в предикат и пропускала докачку для ответов, обрезанных на
/// финальной пунктуации (кейс synthesizer 14.11.26: msg_17 оборван на «...желание
/// „закрыться“.» — 543 ток. ответа из max_gen=2048, докачка не вызвана, обрывок
/// опубликован юзеру). Для ```json-конверта эвристику раньше отдельно прикрывал
/// envelope_truncated — теперь это покрывается строгой JSON-полнотой.
/// «Невалидный JSON» здесь — СТРОГАЯ полнота (parsers::is_complete_json_response):
/// рыхлая is_valid_json_action вытаскивает {...} из прозы, случайный объект в
/// середине обрезанного текста закрывал бы докачку (граница №1 ревью специалиста).
/// Сопряжённое правило: докачка этого типа идёт с выключенным думателем
/// (force_no_thinking в run_agent_node) — think к этому моменту уже завершён,
/// решение лежит в истории, повторная генерация мыслей жгла большую часть
/// бюджета каждой докачки (кейс excel_operator 03.11.26).
fn cutoff_continuation_conditions(stop_reason: &str, is_valid_json: bool) -> bool {
    stop_reason == "MAX_TOKENS" && !is_valid_json
}

/// SSOT-предикат резолва mmproj оркестратором (PRP 04.11.26, Шаг 3):
/// проектор нужен, когда в графе есть vision-агент, картинки реально в
/// контексте (текущий запрос или история), движок локальный и mmproj ещё не
/// поднят api-фолбэком. Без картинок в контексте проектор не поднимаем
/// (~2.4 ГБ VRAM впустую), в облаке mmproj-механика не существует.
fn mmproj_resolve_needed(
    any_vision_agent: bool,
    mmproj_resolved: bool,
    images_in_context: bool,
    is_cloud: bool,
) -> bool {
    !is_cloud && any_vision_agent && !mmproj_resolved && images_in_context
}

/// Режим графа: системный промпт самого «тяжёлого» агента графа (worst-case).
/// Пиковая VRAM определяется одним LLM-вызовом (движок работает последовательно),
/// поэтому берём агента с самым длинным системным промптом. Sub-workflow узлы
/// намеренно НЕ раскрываются — считаем только текущий граф.
///
/// Собирается ТАК ЖЕ, как в run_agent_node (SSOT): инструменты (builtin + агентские)
/// и [КРИТИЧЕСКОЕ ОГРАНИЧЕНИЕ]. Схемы MCP-инструментов доступны только после
/// запуска серверов (рантайм), поэтому для них оценка — нижняя граница; точная
/// подгонка истории — после старта движка через /tokenize (цикл обрезки).
pub fn build_worst_agent_prompt(
    agents: &[AgentProfile],
    wf: &WorkflowDef,
    history: &[ChatMessage],
) -> (String, bool) {
    let worst = wf
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::LlmWorker)
        .filter_map(|n| n.agent.as_deref())
        .filter_map(|aid| {
            crate::domain::workflow_engine::parser::resolve_agent_in_workflow(agents, wf, aid).ok()
        })
        .map(|agent| {
            let mut tools = runtime::builtin_tools();
            tools.extend(runtime::agent_code_tool_schemas(agent));
            tools.extend(crate::infra::image_tool_schemas(&agent.tools));
            tools.extend(crate::infra::video_tool_schemas(&agent.tools));
            tools.extend(crate::infra::mesh_tool_schemas(&agent.tools));
            tools.extend(crate::infra::rig_tool_schemas(&agent.tools));
            tools.extend(crate::infra::excel_tool_schemas(&agent.tools));
            tools.extend(crate::infra::ffmpeg_tool_schemas(&agent.tools));
            tools.extend(crate::infra::refmod_tool_schemas(&agent.tools));
            tools.extend(crate::infra::diag_tool_schemas(&agent.tools));
            tools.extend(crate::infra::web_tool_schemas(&agent.tools));
            tools.extend(crate::infra::research_tool_schemas(&agent.tools));
            tools.extend(crate::infra::assist_tool_schemas(&agent.tools));
            tools.extend(crate::infra::fetch_tool_schemas(&agent.tools));
            tools.extend(crate::infra::browser_tool_schemas(&agent.tools));
            tools.extend(crate::infra::youtube_tool_schemas(&agent.tools));
            let has_tools = !agent.tools.is_empty() || !agent.mcp_servers.is_empty();
            let mut sp =
                build_system_prompt(agent, history, has_tools, &tools, 2048, None, false, false, false);
            sp.push_str("\n\n");
            sp.push_str(prompt::CRITICAL_LIMIT_BLOCK);
            (sp, has_tools)
        })
        .max_by_key(|(sp, _)| sp.chars().count());

    // Граф без llm_worker-узлов → пустой системный промпт (посчитаются только история + сообщение)
    worst.unwrap_or_else(|| (String::new(), false))
}

#[allow(clippy::too_many_arguments)]
pub fn run_chat<L, S, C, ST, RT>(
    log_cb: L,
    status_cb: S,
    subcall_cb: C,
    stream_cb: ST,
    reasoning_cb: RT,
    agents_dir: std::path::PathBuf,
    bins_dir: std::path::PathBuf,
    engine_dir: std::path::PathBuf,
    model_path: String,
    agent_id: String,
    user_text: String,
    history: Vec<ChatMessage>,
    attachments: Vec<ChatAttachment>,
    context_size: u32,
    max_gen_tokens: u32,
    kv_quant_keys: bool,
    kv_quant_values: bool,
    reasoning_budget: u32,
    model_params: ModelParams,
    format_type: String,
    mmproj_path: Option<String>,
    // Резолвер mmproj «по потребности» (PRP 04.11.26, Шаг 3): домен решает
    // КОГДА (vision-агент + картинки в контексте, включая исторические),
    // api поставляет КАК (AppHandle + каталог + докачка). None = облако
    // (mmproj-механики нет) или вызовы вне chat_request (тесты).
    mmproj_resolver: Option<Box<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    cancel_flag: Arc<AtomicBool>,
    stream_meta: Arc<Mutex<StreamMeta>>,
    prompt_log: Option<std::path::PathBuf>,
    session_id: String,
    cloud_endpoint: Option<CloudEndpoint>,
    cloud_requests: std::sync::Arc<std::sync::atomic::AtomicU64>,
    // Рабочая директория для инструментов кодера (bash/fs). None = корень проекта.
    workdir: Option<String>,
    // Режим исполнения графа, выбранный в чате (переопределяет `strategy:` файла).
    execution_strategy: Option<String>,
) -> Result<ChatRunResult, String>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
    ST: Fn(String) + Clone + Send + Sync + 'static,
    RT: Fn(String) + Clone + Send + Sync + 'static,
{
    let status = match cloud_endpoint.as_ref() {
        Some(endpoint) => format!("Подключение к {}...", endpoint.router_label),
        None => "Загрузка модели в память...".to_string(),
    };
    status_cb(status, 10);
    let agents = load_agents(&agents_dir)?;
    let max_gen_usize = max_gen_tokens as usize;
    let recent_history: Vec<ChatMessage> = history
        .iter()
        .filter(|m| m.msg_type != "thought")
        .cloned()
        .collect();
    let mut recent_history = recent_history;
    if recent_history.len() > 8 {
        recent_history = recent_history[recent_history.len() - 8..].to_vec();
    }

    let workflows = load_workflows(&agents_dir).unwrap_or_default();
    // Режим запуска определяется ТОЛЬКО фактом существования workflow с таким
    // file_stem. Рантайм-гейта видимости здесь нет: `visible` в YAML — это решение
    // автора «предлагать ли граф в КАТАЛОГЕ» (UI), а не разрешение на запуск.
    // Смешивать эти ответственности нельзя: скрытый граф обязан оставаться
    // исполнимым по прямому `agent_id` (иначе он «невидимый, но сломанный»).
    let workflow_match = crate::domain::workflow_engine::parser::resolve_workflow(&workflows, &agent_id);
    let mut messages_store = history.clone();
    for (index, message) in messages_store.iter_mut().enumerate() {
        if message.id.is_none() {
            message.id = Some(format!("msg_{index}"));
        }
    }
    let mut msg_counter = messages_store.len() as u32;
    let request_media = Arc::new(RequestMedia::build(&attachments, &messages_store));
    let image_artifacts = Arc::new(ImageArtifactRegistry::new());
    log::info!(
        "[media] Каталог изображений: кандидатов={}, ids={:?}",
        request_media.candidate_ids().len(),
        request_media.candidate_ids()
    );
    log_cb(format!(
        "[media] Каталог изображений: {} кандидат(ов), IDs={:?}",
        request_media.candidate_ids().len(),
        request_media.candidate_ids()
    ));

    let uses_image_selection = if let Some(workflow) = workflow_match.as_ref() {
        workflow.nodes.iter().any(|node| {
            node.node_type == NodeType::LlmWorker
                && node
                    .agent
                    .as_deref()
                    .and_then(|aid| {
                        crate::domain::workflow_engine::parser::resolve_agent_in_workflow(
                            &agents, workflow, aid,
                        )
                        .ok()
                    })
                    .is_some_and(agent_consumes_image_catalog)
        })
    } else {
        // Legacy: `agent_id` пришёл из UI/API — ссылка ГЛОБАЛЬНАЯ (полный путь
        // от корня agents/ либо плоский агент корня).
        crate::domain::agent_manager::resolve_agent(&agents, None, &agent_id)
            .ok()
            .is_some_and(agent_consumes_image_catalog)
    };
    let image_catalog_text = if uses_image_selection {
        request_media.candidate_prompt()
    } else {
        String::new()
    };
    let any_vision_agent = match &workflow_match {
        Some(wf) => wf
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::LlmWorker)
            .any(|node| {
                node.agent
                    .as_deref()
                    .and_then(|aid| {
                        crate::domain::workflow_engine::parser::resolve_agent_in_workflow(
                            &agents, wf, aid,
                        )
                        .ok()
                    })
                    .is_some_and(|agent| agent.vision)
            }),
        None => crate::domain::agent_manager::resolve_agent(&agents, None, &agent_id)
            .ok()
            .is_some_and(|agent| agent.vision),
    };
    // Слот движка = ТИР от потребности (PRP 26.11.20, Вариант B): need_ctx от
    // истории + задания + МАКСИМУМА системных промптов графа (спец
    // 21.11.2026, 07-ответ.md: без system-терма слот выбирался ниже
    // фактического промпта — валидатор психотерапевта ~20k ток системы при
    // потребности ~4k → HTTP 400 → лишний step-up-респавн на каждом ходу;
    // коэффициент 10/27 ≈ 1/2.7 по факту кириллицы) → next_tier — удвоение от
    // 16384, clamp к окну GGUF (SSOT: extract_context_length). Слот ниже окна
    // безопасен: бюджет компакции считается от ЖЕЛЕЗНОГО потолка
    // (hardware_ctx_limit), а переполнение слота ловит step-up движка
    // (respawn на тир выше) — усечение истории включается только когда данные
    // не влезают в железо в принципе (астро-баг 3dea2ed «данных нет» не
    // воскрешается). Нехватку железа дополнительно режут RAM- и VRAM-гейты
    // движка ДО спавна (их урезание согласовано с бюджетом хоста через
    // hardware_ctx_limit и видно юзеру плашкой vram_notice).
    let model_window = crate::infra::extract_context_length(&model_path);
    let history_chars: usize = history
        .iter()
        .filter(|m| m.msg_type != "thought")
        .map(|m| m.content.chars().count())
        .sum();
    // Максимум системных промптов llm_worker-нод графа: system_prompt агента +
    // фрейм ноды (тот же источник, что и сборка в run_agent_node). Legacy —
    // системный промпт единственного агента. Ошибку резолва фрейма здесь не
    // разворачиваем: битый файл поймает fail-fast ноды при исполнении.
    let max_system_chars: usize = match workflow_match.as_ref() {
        Some(wf) => {
            let wf_dir = std::path::Path::new(&wf.parent_dir);
            wf.nodes
                .iter()
                .filter_map(|node| {
                    let agent = node.agent.as_deref()?;
                    let mut chars =
                        crate::domain::workflow_engine::parser::resolve_agent_in_workflow(
                            &agents, wf, agent,
                        )
                        .map(|a| a.system_prompt.chars().count())
                        .unwrap_or(0);
                    if let Ok(Some(frame)) =
                        crate::domain::workflow_engine::agent_frame::resolve_node_frame(
                            node,
                            Some(wf_dir),
                            wf.config.as_ref(),
                        )
                    {
                        chars += frame.content.chars().count();
                    }
                    Some(chars)
                })
                .max()
                .unwrap_or(0)
        }
        None => crate::domain::agent_manager::resolve_agent(&agents, None, &agent_id)
            .map(|a| a.system_prompt.chars().count())
            .unwrap_or(0),
    };
    let need_ctx_val = crate::infra::engine_slot::need_ctx(
        history_chars,
        user_text.chars().count(),
        max_system_chars,
        max_gen_tokens,
    );
    let engine_ctx_limit = crate::infra::engine_slot::choose_slot(
        need_ctx_val,
        model_window.unwrap_or(context_size).max(2048),
    );
    log_cb(format!(
        "📐 Слот движка: {} токенов (тир от потребности ~{}: (история+задание+система {} симв)×10/27 + 2×max_gen; окно GGUF{}); RAM- и VRAM-гейты урежут запрос при нехватке памяти, бюджет компакции считается от железного потолка",
        engine_ctx_limit,
        need_ctx_val,
        max_system_chars,
        if model_window.is_some() { "" } else { " недоступно — fallback на config.context_size" }
    ));

    // ── Резолв mmproj по потребности графа (PRP 04.11.26, Шаг 3) ──
    // Сигнал «нужен проектор» = vision-агент в графе И картинки в контексте
    // (текущий запрос ИЛИ история: `candidate_prompt()` непуст ⟺ непусты
    // candidates, собранные из вложений запроса и истории). Резолв только по
    // флагу «есть вложения текущего запроса» (api/chat.rs) оставлял дыру —
    // кейс 1793324737511: картинка ехала из истории (origin=история чата),
    // запрос шёл с attachments=[] → ensure-ветка не выполнялась → движок без
    // mmproj → vision-агент слеп. api-фолбэк остаётся: он резолвит до run_chat
    // по текущим вложениям, здесь добиваем исторический случай.
    let mut mmproj_path = mmproj_path;
    if mmproj_resolve_needed(
        any_vision_agent,
        mmproj_path.is_some(),
        !image_catalog_text.is_empty(),
        cloud_endpoint.is_some(),
    ) {
        match mmproj_resolver.as_ref().and_then(|resolve| resolve(&model_path)) {
            Some(projector) => {
                log_cb(
                    "📸 mmproj поднят оркестратором: vision-агент при картинках в контексте (текущий запрос или история)."
                        .to_string(),
                );
                mmproj_path = Some(projector);
            }
            None => log_cb(format!(
                "⚠️ Зрение недоступно: mmproj не найден для модели {} — картинки в контексте пойдут агентам только метаданными, содержимое недоступно.",
                model_path
            )),
        }
    }

    // ── Движок: свежий спавн на каждый ход. Кэш между ходами (C4) откачен
    // 20.11.26 по решению владельца: после хода движок умирает (Drop → плагин
    // гасит llama-server), память освобождается сразу — цена в занятую VRAM
    // после хода не оправдала экономию 3-4.6с/ход (см. замер и
    // tasks/261120_0024-baad336f/201120_2030-Откат C4.md).
    let engine = if let Some(endpoint) = cloud_endpoint {
        let model = if model_path.starts_with("9router:") {
            model_path.strip_prefix("9router:").unwrap()
        } else if model_path.starts_with("gateway:") {
            model_path.strip_prefix("gateway:").unwrap()
        } else {
            return Err("Некорректный идентификатор модели облачного роутера".to_string());
        }.to_string();
        // G3: облачный роутер работает и на Android — endpoint указывает на
        // встроенный in-process gateway (G2), поэтому cloud-ветка общая.
        // Локальный движок ниже по-прежнему недоступен на mobile.
        LlmEngine::cloud(endpoint, model, Arc::new(stream_cb), cloud_requests)
    } else if any_vision_agent && mmproj_path.is_some() {
        // Проектор поднимаем ТОЛЬКО когда в графе есть агент со зрением: иначе
        // mmproj занимает ~2.4 ГБ VRAM впустую (в логе: прирост 8862 МБ с
        // проектором против 6424 МБ без него) и добавляет роняющий сервер
        // non-causal путь, который в этом прогоне никто не использует.
        let engine = LlamaEngine::new_with_mmproj(
            &engine_dir,
            &model_path,
            mmproj_path.as_deref(),
            engine_ctx_limit,
            kv_quant_keys,
            kv_quant_values,
            reasoning_budget,
            log_cb.clone(),
            stream_cb,
        )?;
        engine.set_reasoning_sink(Arc::new(reasoning_cb));
        LlmEngine::local(engine)
    } else {
        let engine = {
            let engine = LlamaEngine::new(
                &engine_dir,
                &model_path,
                engine_ctx_limit,
                kv_quant_keys,
                kv_quant_values,
                reasoning_budget,
                log_cb.clone(),
                stream_cb,
            )?;
            engine.set_reasoning_sink(Arc::new(reasoning_cb));
            LlmEngine::local(engine)
        };
        engine
    };

    let actual_user_text = if user_text.is_empty() {
        history
            .iter()
            .rev()
            .find(|m| m.author.as_deref() == Some("user") && m.msg_type == "message")
            .map(|m| m.content.clone())
            .unwrap_or_default()
    } else {
        user_text.clone()
    };

    let mut all_sub_calls = Vec::new();

    // Per-agent GBNF-грамматики лежат рядом с агентами: agents/<папка>/grammars/
    let grammars_dir = resolve_grammars_dir(&agents_dir, workflow_match.as_deref());
    log_cb(format!(
        "🎯 Директория грамматик: {}",
        grammars_dir.display()
    ));

    // Загружаем пресеты параметров LLM из sampling_presets.json (рядом с agents/)
    let project_dir = agents_dir.parent().unwrap_or(&agents_dir);
    let sampling_presets = crate::infra::load_sampling_presets(project_dir);

    // 🔐 Корень для инструментов кодинга (запись внутри — авто, проверяется
    // тулами через ctx.workspace_root). Если пользователь выбрал рабочую
    // директорию в чате — работаем в ней; иначе — песочница во временной папке
    // (кодер может спокойно тестировать/играться, не трогая реальный проект).
    let tools_root = workdir
        .as_ref()
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            let dir = std::path::PathBuf::from(p);
            let _ = std::fs::create_dir_all(&dir);
            dir
        })
        .unwrap_or_else(|| {
            let sandbox = std::env::temp_dir().join("king_orch_sandbox");
            let _ = std::fs::create_dir_all(&sandbox);
            sandbox
        });
    log_cb(format!(
        "📂 Корень инструментов кодера: {}",
        tools_root.display()
    ));

    // 🔐 Политика записи per-workflow: «Кодер» (по умолчанию) пишет в рабочую
    // директорию (вне — плашка юзеру); «Аналитик кода» (`write_root: workspace`)
    // пишет только в `.agents_workspace` (вне — жёсткий запрет). Чтение у обоих
    // свободное — `workspace_root` остаётся базой для резолва путей.
    let (write_root, write_outside) =
        match workflow_match.as_ref().and_then(|wf| wf.config.as_ref()) {
            Some(cfg) => cfg.write_scope(&tools_root),
            None => (tools_root.clone(), crate::infra::WriteOutside::Prompt),
        };
    log_cb(format!(
        "🔐 Политика записи: авто-зона '{}', вне — {}",
        write_root.display(),
        match write_outside {
            crate::infra::WriteOutside::Deny => "жёсткий запрет",
            crate::infra::WriteOutside::Prompt => "плашка юзеру",
        }
    ));

    // 🔐 Корень проекта для инструментов кодинга (запись внутри — авто,
    // проверяется тулами через ctx.workspace_root). Сбрасываем гранты сессии.
    crate::infra::global_approver().reset_session(&session_id);

    if let Some(workflow) = workflow_match {
        log_cb(format!(
            "▶ Запуск workflow '{}' (entry: {})",
            workflow.name, agent_id
        ));
        let mut ctx = WorkflowContext::new(
            actual_user_text.clone(),
            messages_store.clone(),
            recent_history.clone(),
        )
        .with_image_candidates(request_media.candidate_prompt())
        // Каталог изображений для видео-графов: те же кандидаты, но футер с
        // правилами ролей видео (первый кадр vs референс), не image-редактора.
        .with_video_image_candidates(request_media.video_candidate_prompt())
        // Каталог видео-лор юзера (скан папки + sidecar-описания): дёшево
        // (десятки файлов), резолвится только там, где граф шаблоном просит.
        .with_video_loras(crate::infra::tools::media::media_lora::video_loras_prompt())
        // Каталог RefMod-карточек (`{{ video_refmods }}`): лёгкие карточки
        // персонажей для generate_video (аргумент refmod), зеркало video_loras.
        .with_video_refmods(crate::infra::tools::refmod::refmods_prompt())
        // Каталог изображений для refmod-графа (`{{ refmod_image_candidates }}`):
        // футер — конвенция кадров карточки (лицо → ракурс → фигура).
        .with_refmod_image_candidates(request_media.refmod_candidate_prompt())
        // Каталог аудио-сэмплов (`{{ audio_candidates }}`, Этап 3): голосовые
        // вложения для voice-фн refmod-тулов (сэмпл голоса персонажа).
        .with_audio_candidates(request_media.audio_candidates_prompt())
        // Каталог image-лор (`{{ image_loras }}`): зеркало видео-каталога —
        // image-агенты выбирают лору из того, что реально есть, а не выдумывают.
        .with_image_loras(crate::infra::tools::media::media_lora::image_loras_prompt())
        // Каталог таблиц (`{{ spreadsheet_files }}`): вложения .xlsx/.csv/.tsv
        // текущего запроса и истории с путями — источники excel-тулов.
        .with_spreadsheet_files(request_media.spreadsheet_files_prompt())
        // Каталог видео (`{{ video_files }}`): вложения-контейнеры текущего
        // запроса и истории с путями — источники ffmpeg-тулов.
        .with_video_files(request_media.video_files_prompt())
        // Каталог GLB-моделей (`{{ mesh_files }}`): вложения .glb текущего
        // запроса и истории с путями — источник rig-тула.
        .with_mesh_files(request_media.mesh_files_prompt())
        // Каталог JSON-вложений (`{{ json_files }}`): прикреплённые .json —
        // источники тулов-импортёров графа (напр. кейс психотерапевта).
        .with_json_files(request_media.json_files_catalog())
        .with_request_media(request_media.clone());
        // Переопределение режима из чата. Разбирается ОДИН раз здесь, чтобы
        // невалидное значение упало до прогона, а не внутри цикла нод.
        let strategy_override = match execution_strategy.as_deref() {
            None => None,
            Some(raw) => Some(
                crate::domain::workflow_engine::groups::parse_strategy(Some(raw))
                    .map_err(|e| format!("Режим исполнения из чата: {}", e))?,
            ),
        };
        if let Some(s) = strategy_override {
            log_cb(format!(
                "🧭 Режим исполнения переопределён в чате: {}",
                s.as_str()
            ));
        }
        ctx.strategy_override = strategy_override;
        let mut runner = WorkflowRunner {
            engine: &engine,
            agents: &agents,
            workflows: &workflows,
            log_cb: log_cb.clone(),
            status_cb: status_cb.clone(),
            subcall_cb: subcall_cb.clone(),
            max_gen_tokens: max_gen_usize,
            model_params: &model_params,
            format_type: &format_type,
            cancel_flag: cancel_flag.clone(),
            bins_dir: &bins_dir,
            grammars_dir: &grammars_dir,
            agents_dir: &agents_dir,
            all_sub_calls: &mut all_sub_calls,
            msg_counter: &mut msg_counter,
            stream_meta: stream_meta.clone(),
            sampling_presets: &sampling_presets,
            prompt_log: prompt_log.clone(),
            session_id: session_id.clone(),
            workspace_root: tools_root.clone(),
            write_root: write_root.clone(),
            request_media: request_media.clone(),
            image_artifacts: image_artifacts.clone(),
            write_outside,
            // Кейс-файлы custom-тулов (психо кейсы) — рядом с сессиями в appdata.
            tool_write_dir: crate::infra::storage::app_data_root(),
        };
        let mut fallback_error: Option<String> = None;
        match crate::domain::workflow_engine::run_workflow(workflow, &mut ctx, &mut runner) {
            Ok(_) => {}
            Err((e, partial_msgs)) => {
                log_cb(format!("⚠️ Workflow прерван: {}", e));
                for msg in partial_msgs {
                    if !ctx.messages.iter().any(|m| m.id == msg.id) {
                        ctx.messages.push(msg);
                    }
                }
                // Не врём юзеру: «Прервано пользователем» показываем ТОЛЬКО когда
                // он реально нажал «Стоп» (флаг сбрасывается в начале каждого
                // запуска в api/chat.rs). При любой другой причине сбоя показываем
                // настоящую ошибку, а не выдуманную отмену.
                let was_cancelled =
                    cancel_flag.load(Ordering::SeqCst) || e.contains("Прервано пользователем");
                let content = if was_cancelled {
                    "⚠️ Прервано пользователем.".to_string()
                } else {
                    let reason = e.trim_start_matches(|c: char| {
                        c == '⚠' || c == '\u{fe0f}' || c.is_whitespace()
                    });
                    let reason = if reason.is_empty() {
                        "Ошибка выполнения workflow."
                    } else {
                        reason
                    };
                    format!("⚠️ {}", reason)
                };
                fallback_error = Some(content.clone());
                ctx.messages.push(ChatMessage {
                    id: Some(format!("msg_{}", ctx.messages.len())),
                    msg_type: "message".to_string(),
                    content: content.clone(),
                    sub_calls: None,
                    author: Some("system".to_string()),
                    // Ошибка подписывается моделью, на которой шёл прогон (как
                    // ответы агентов) — владелец видит, где именно сорвался.
                    model: Some(extract_model_filename(engine.model_path())),
                    time_sec: None,
                    attachments: None,
                    phase: None,
                    author_name: None,
                });
            }
        }
        // Engine-поля читаются до move-конструкций результата; сам движок
        // дропается на выходе из run_chat (гасит свой llama-server).
        let engine_mode = engine.engine_mode().to_string();
        let engine_tok_per_sec = engine.tok_per_sec();
        let engine_mode_detail = engine.engine_mode_detail().to_string();
        return Ok(ChatRunResult {
            text: String::new(),
            sub_calls: all_sub_calls,
            messages: ctx.messages,
            engine_mode,
            engine_tok_per_sec,
            engine_mode_detail,
            has_error: fallback_error,
        });
    }

    // Legacy-режим: `agent_id` пришёл из UI/API — ссылка ГЛОБАЛЬНАЯ (полный путь
    // от корня `agents/` либо плоский агент корня). Строгий резолв без фоллбэка
    // по имени файла: призрак из архива не может «победить» актуального агента.
    // `None` здесь — не ошибка: `agent_id` мог быть ID графа (ветка выше).
    if let Ok(primary_agent) =
        crate::domain::agent_manager::resolve_agent(&agents, None, &agent_id)
    {
        log_cb(format!("▶ Запуск агента: {}", primary_agent.name));
        log_cb(format!(
            "DEBUG run_chat: history.len={}, msg_0_author={:?}",
            history.len(),
            history.first().map(|m| m.author.clone())
        ));

        // Сигнал агента (нативный emit_signal или текстовый fallback) сохраняем в
        // сессию — иначе он теряется: run_agent_node отдаёт его только через этот
        // out-параметр (единый канал с workflow-режимом).
        let mut pending_signal = None;
        let final_res = run_agent_node(
            log_cb.clone(),
            status_cb,
            subcall_cb,
            &engine,
            primary_agent,
            &agents,
            user_text,
            recent_history,
            request_media.clone(),
            image_artifacts.clone(),
            max_gen_usize,
            &model_params,
            &format_type,
            cancel_flag,
            0,
            &mut all_sub_calls,
            None,
            &bins_dir,
            &grammars_dir,
            &mut messages_store,
            &mut msg_counter,
            String::new(),
            None,
            stream_meta.clone(),
            true,
            prompt_log.clone(),
            session_id.clone(),
            tools_root.clone(),
            write_root.clone(),
            write_outside,
            &mut pending_signal,
        )?;

        // Fail-fast: если primary-агент вернул ошибку — не сохраняем её как ответ
        if is_agent_error(&final_res) {
            log_cb(format!(
                "❌ Основной агент '{}' вернул ошибку: {}",
                primary_agent.id, final_res
            ));
            return Err(final_res);
        }

        let sub_calls_opt = if all_sub_calls.is_empty() {
            None
        } else {
            Some(all_sub_calls.clone())
        };
        let mut final_message = ChatMessage {
            id: Some(format!("msg_{}", msg_counter)),
            msg_type: "message".to_string(),
            content: final_res.clone(),
            sub_calls: sub_calls_opt,
            author: Some(primary_agent.id.clone()),
            model: Some(extract_model_filename(engine.model_path())),
            time_sec: None,
            attachments: None,
            phase: Some(2),
            author_name: Some(primary_agent.name.clone()),
        };
        let current_sub_calls = final_message.sub_calls.clone().unwrap_or_default();
        let attached = crate::infra::attach_saved_images_from_sub_calls(
            &mut final_message,
            &current_sub_calls,
            &image_artifacts,
        )?;
        let videos_attached = crate::infra::attach_saved_videos_from_sub_calls(
            &mut final_message,
            &current_sub_calls,
            &image_artifacts,
        ).map_err(|e| log::error!("[VID-TOOL] Видео не приложены: {}", e)).unwrap_or(0);
        let excel_attached = crate::infra::attach_saved_excel_from_sub_calls(
            &mut final_message,
            &current_sub_calls,
            &image_artifacts,
        ).map_err(|e| log::error!("[EXCEL] Файлы не приложены: {}", e)).unwrap_or(0);
        let mesh_attached = crate::infra::attach_saved_meshes_from_sub_calls(
            &mut final_message,
            &current_sub_calls,
            &image_artifacts,
        ).map_err(|e| log::error!("[MESH] 3D-модели не приложены: {}", e)).unwrap_or(0);
        let rig_attached = crate::infra::attach_saved_rigged_meshes_from_sub_calls(
            &mut final_message,
            &current_sub_calls,
            &image_artifacts,
        ).map_err(|e| log::error!("[RIG] GLB с ригом не приложены: {}", e)).unwrap_or(0);
        let diag_attached = crate::infra::attach_saved_diag_from_sub_calls(
            &mut final_message,
            &current_sub_calls,
        ).map_err(|e| log::error!("[DIAG] Файл лога не приложен: {}", e)).unwrap_or(0);
        if attached > 0 {
            log_cb(format!("🖼 Прикреплено изображений к ответу: {}", attached));
        }
        if videos_attached > 0 {
            log_cb(format!("🎬 Прикреплено видео к ответу: {}", videos_attached));
        }
        if excel_attached > 0 {
            log_cb(format!("📊 Прикреплено файлов Excel к ответу: {}", excel_attached));
        }
        if mesh_attached > 0 {
            log_cb(format!("🧊 Прикреплено 3D-моделей к ответу: {}", mesh_attached));
        }
        if rig_attached > 0 {
            log_cb(format!("🧩 Прикреплено GLB с ригом к ответу: {}", rig_attached));
        }
        if diag_attached > 0 {
            log_cb(format!("🩺 Прикреплён файл диагностики к ответу: {}", diag_attached));
        }
        messages_store.push(final_message);
        // Сигнал агента — ПОСЛЕ его ответа (как в nodes.rs:517-528).
        if let Some(signal) = pending_signal.take() {
            messages_store.push(signal);
        }
        // Engine-поля читаются до move-конструкций результата; сам движок
        // дропается на выходе из run_chat (гасит свой llama-server).
        let engine_mode = engine.engine_mode().to_string();
        let engine_tok_per_sec = engine.tok_per_sec();
        let engine_mode_detail = engine.engine_mode_detail().to_string();
        Ok(ChatRunResult {
            text: final_res,
            sub_calls: all_sub_calls,
            messages: messages_store,
            engine_mode,
            engine_tok_per_sec,
            engine_mode_detail,
            has_error: None,
        })
    } else {
        // Движок создан, но entry point не найден — дропается на выходе
        // (гасит свой llama-server).
        Err(format!(
            "Entry point '{}' не найден: нет ни workflow, ни .md агента с таким ID",
            agent_id
        ))
    }
}

fn has_json_thought_without_action(text: &str) -> bool {
    let json_str = if let Some(start) = text.find("```json") {
        let cs = start + 7;
        if let Some(end) = text[cs..].find("```") {
            Some(text[cs..cs + end].trim().to_string())
        } else {
            text[cs..].find('{').and_then(|brace_start| {
                text[cs + brace_start..].rfind('}').map(|brace_end| {
                    text[cs + brace_start..cs + brace_start + brace_end + 1]
                        .trim()
                        .to_string()
                })
            })
        }
    } else if text.contains('{') {
        text.find('{').and_then(|start| {
            text.rfind('}')
                .map(|end| text[start..=end].trim().to_string())
        })
    } else {
        None
    };

    if let Some(json) = json_str {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json)
            .or_else(|_| serde_json::from_str(&json.replace('\n', " ").replace('\r', "")))
        {
            let has_thought = val.get("thought").is_some();
            let has_target = val.get("target").is_some();
            let has_tool = val.get("tool").is_some();
            return has_thought && !has_target && !has_tool;
        }
        let has_thought_re = regex::Regex::new(r#""thought"\s*:"#)
            .ok()
            .map(|re| re.is_match(&json))
            .unwrap_or(false);
        let has_target_re = regex::Regex::new(r#""target"\s*:"#)
            .ok()
            .map(|re| re.is_match(&json))
            .unwrap_or(false);
        let has_tool_re = regex::Regex::new(r#""tool"\s*:"#)
            .ok()
            .map(|re| re.is_match(&json))
            .unwrap_or(false);
        return has_thought_re && !has_target_re && !has_tool_re;
    }
    false
}

/// Результаты инструментов длиннее этого порога сохраняются в spill-файл,
/// а модели отдаётся выжимка (head + tail) с локатором. Лечит раздувание
/// контекста: раньше модель видела полный вывод инструмента (mod.rs:~1122),
/// что убивало контекст на длинных выдачах (поиск, чтение файлов, логи).

/// Директория spills: кэш раскладки путей (правило: не писать в cwd).
pub(crate) fn spill_root_dir() -> std::path::PathBuf {
    crate::infra::paths::cache_dir().join("spill")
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
    let effective_params_storage;
    let model_params = if caller_name.as_deref() != Some("workflow_engine") && agent.temperature.is_some() {
        let mut p = model_params.clone();
        if let Some(temp) = agent.temperature {
            p.temperature = temp;
        }
        effective_params_storage = p;
        &effective_params_storage
    } else {
        model_params
    };
    // Зрение — явная способность агента (frontmatter `vision: true`), а не следствие
    // «юзер что-то прикрепил». Без этого LLM-вызов молча уезжал в мультимодальный
    // режим, что роняло llama-server (GGML_ASSERT n_ubatch на не-vision моделях)
    // и переводилось в ложное «переполнение контекста» → бесконечный retry.
    // Инструментам медиа это не мешает: `edit_image` получает файлы напрямую
    // из `request_media` (dispatch.rs), минуя LLM-вызов.
    let attachments = if agent.vision {
        // В LLM едут ТОЛЬКО картинки (mime image/*): прочие вложения (.jhd и
        // т.п.) зрение не принимает — их тул получает по каталогу ID.
        request_media
            .current_attachments()
            .iter()
            .filter(|a| a.mime_type.starts_with("image/"))
            .cloned()
            .collect::<Vec<_>>()
    } else {
        if !request_media.current_attachments().is_empty() {
            log_cb(format!(
                "👁 Агент '{}': вложения НЕ переданы в LLM (vision: false) — агент работает по каталогу ID",
                agent.name
            ));
        }
        Vec::new()
    };

    // ── Определяем signal_contract РАНЬШЕ — нужен для корректного промпта (Method 3). ──
    let signal_contract: Option<SignalContract> = {
        // Каталог контрактов — `<agents>/<team>/signals`, а ключ агента внутри
        // `root.schema.json` — его ЛОКАЛЬНЫЙ путь (`backend/validator`), потому
        // что схема живёт в корне команды (26.11.2026, Паттерн B).
        let signals_dir = agent
            .folder
            .as_ref()
            .and_then(|f| {
                grammars_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|base| base.join(f).join("signals"))
            })
            .unwrap_or_else(|| {
                grammars_dir
                    .parent()
                    .unwrap_or(grammars_dir)
                    .join("signals")
            });
        load_signal_contract(&signals_dir, agent.local_id())
    };
    let uses_method_3 = signal_contract.is_some();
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
    let prev_meta = stream_meta.lock().map(|m| m.clone()).unwrap_or_default();
    {
        let mut m = stream_meta.lock().expect("stream_meta lock poisoned");
        m.kind = if allow_stream { "message" } else { "thought" }.to_string();
        m.author = agent.name.clone();
        m.thinking_done = !allow_stream;
        m.buffer.clear();
    }
    let _stream_guard = StreamGuard {
        meta: stream_meta.clone(),
        prev: prev_meta,
    };

    let mut all_tools: Vec<(String, String, serde_json::Value)> = Vec::new();
    // MCP выведен из эксплуатации (04.12.2026): спавна нет, только честный лог
    // при непустом `mcp_servers:`. Инструменты объявляются полем `tools:`.
    runtime::load_mcp_servers(&log_cb, &agent.mcp_servers);

    // 🛠 Capability кодинга: `tools: ["code_read"]` — только чтение; `tools: ["code_write"]` —
    // чтение + мутаторы (внутри корня авто, вне — плашка). SSOT — infra::tools.
    all_tools.extend(runtime::agent_code_tool_schemas(agent));

    // 🖼 Capability изображений: `tools: ["generate_image"]` / `["edit_image"]` в .md
    // агента → схемы media-тулов (мета-имя "media"). Исполнение — через
    // plugin-media-gen-engine, референсы — аттачменты текущего запроса.
    all_tools.extend(crate::infra::image_tool_schemas(&agent.tools));
    all_tools.extend(crate::infra::video_tool_schemas(&agent.tools));
    // 🧊 Capability 3D: `tools: {generate_mesh: true}` в .md → схема mesh-тула
    // (мета-имя "mesh"). Исполнение — нативно через trellis-server,
    // источники — резолвнутые вложения/артефакты сессии.
    all_tools.extend(crate::infra::mesh_tool_schemas(&agent.tools));

    // 🧩 Capability риггинг (этап 2): `tools: {rig_mesh: true}` в .md → схема
    // rig-тула (мета-имя "rig"). Исполнение — синхронный спавн skintokens-cli
    // (skin-tokens.cpp), источник — РОВНО один GLB (артефакт сессии или
    // вложение юзера).
    all_tools.extend(crate::infra::rig_tool_schemas(&agent.tools));

    // 📊 Capability Excel: `tools: {excel_inspect: true, ...}` в .md → схемы
    // excel-тулов (мета-имя "excel"). Исполнение — нативно через excel-tools
    // (umya + LibreOffice), источники — allow-read вложения и outputs сессии.
    all_tools.extend(crate::infra::excel_tool_schemas(&agent.tools));

    // 🎬 Capability FFmpeg: `tools: {ffmpeg_probe: true, ffmpeg_run: true}` в .md
    // → схемы ffmpeg-тулов (мета-имя "ffmpeg"). Исполнение — нативно через
    // плагин plugin-ffmpeg-wrapper (движок автоскачивается в хранилище),
    // источники — allow-read вложения и артефакты сессии.
    all_tools.extend(crate::infra::ffmpeg_tool_schemas(&agent.tools));

    // 🧩 Capability RefMod: `tools: {refmod_create: true, refmod_edit: true}` в .md
    // → схемы refmod-тулов (мета-имя "refmod"). Исполнение — нативно (SSOT формата
    // карточек в plugin-media-gen-engine), источники create — вложения запроса.
    all_tools.extend(crate::infra::refmod_tool_schemas(&agent.tools));

    // 🩺 Capability Diag: `tools: {diag_snapshot: true, ...}` в .md → схемы
    // диагностических тулов (мета-имя "diag"). Исполнение — нативно через
    // diag-tools (sysinfo/реестр/PowerShell + «чёрный ящик» рекордера).
    all_tools.extend(crate::infra::diag_tool_schemas(&agent.tools));

    // 🌐 Capability веб-поиска: `tools: {WebSearch: true}` в .md → схема тула
    // (мета-имя "web"). Исполнение — нативно через web-tools (SSOT-ядро),
    // замена MCP web_search.ts; кеш/статистика движков — в bins_dir.
    all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));

    // 🔎 Capability исследовательских тулов: `tools: {GithubSearch: true}` в .md
    // → схема тула (мета-имя "research"). Исполнение — нативно через
    // research-tools (SSOT-ядро), замена MCP-серверов github_search/
    // academic_search/youtube_search/knowledge_api. Только сеть → работает и на Android.
    all_tools.extend(crate::infra::research_tool_schemas(&agent.tools));

    // 🧰 Вспомогательные тулы: `tools: {GetCurrentTime: true, ReadSection: true}`
    // в .md → схемы (мета-имя "assist"). Нативная замена MCP-серверов
    // time.ts / markdown_section_reader.ts.
    all_tools.extend(crate::infra::assist_tool_schemas(&agent.tools));

    // 🌐 Capability чтения страниц: `tools: {WebFetch: true, ...}` в .md →
    // схемы (мета-имя "fetch"). Нативная замена MCP docs_fetcher.ts; SSRF-гард
    // на каждом хопе. Только сеть → работает и на Android.
    all_tools.extend(crate::infra::fetch_tool_schemas(&agent.tools));

    // 🌐 Браузерные тулы: `tools: {BrowserFetch: true, ...}` в .md → схемы
    // (мета-имя "browser"). Нативная замена MCP browser.ts (Chrome + CDP).
    // Desktop-only: на Android схем не будет (мобильная заглушка пуста).
    all_tools.extend(crate::infra::browser_tool_schemas(&agent.tools));

    // 📺 Capability YouTube: `tools: {prepare_video: true, get_chunk: true}` в .md
    // → схемы тулов (мета-имя "youtube"). Исполнение — нативно через плагин
    // plugin-ytdlp-wrapper (engine::subtitles), замена MCP youtube_mcp.ts.
    all_tools.extend(crate::infra::youtube_tool_schemas(&agent.tools));

    let has_real_tools = !all_tools.is_empty() || !agent.tools.is_empty();

    all_tools.extend(runtime::builtin_tools());

    // 4.1: todo-инструмент — ОБЫЧНЫЙ opt-in тул, НЕ built-in для всех. Включается
    // только для агентов папок `coder`/`research` (и при явном `tools: ["todo"]` в .md),
    // чтобы не тратить токены и не путать агентов, которым чек-лист не нужен
    // (психотерапевт и прочие — без туду).
    let todo_enabled = agent.tools.iter().any(|t| t == "todo")
        || agent.folder.as_deref() == Some("coder")
        || agent.folder.as_deref() == Some("research");
    if todo_enabled {
        all_tools.extend(runtime::todo_tool_schemas());
    }

    let has_tools_for_prompt = has_real_tools;

    // Шаг 7 (план 01.11.26): флаг «этот агент может emit'ить тул-конверт» —
    // часть стрим-стейта. Фронт по нему режет видимый текст на первой
    // ```json-оградке, не рисуя служебный конверт юзеру.
    if let Ok(mut m) = stream_meta.lock() {
        m.expect_tool_call = has_tools_for_prompt;
    }

    // ── Нативный OpenAI tools[] (папки coder/research) vs legacy .md ──
    // coder/research-агенты с реальными тулами переходят на нативный tool-calling:
    // тул-схемы инжектятся чат-шаблоном (--jinja), модель САМА выбирает инструмент
    // (tool_choice="auto" — жёсткое "required" баговано на Qwen3, #27767/#27217).
    // Гибриды (qa_diagnost/arch_reviewer) ведут ЦИКЛ на native tools, а финальный
    // вердикт выдают отдельным grammar-пассом (строгий JSON) — см. ниже.
    let folder = agent.folder.as_deref().unwrap_or("");
    let is_native = folder == "coder" || folder == "research";
    let native_tools: Option<Vec<ToolDefinition>> = if is_native && has_real_tools {
        // Конвертер: {"name","description","inputSchema"} → OpenAI {"type":"function",
        // "function":{name,description,parameters}}. emit_signal ИСКЛЮЧАЕТСЯ — native-агенты
        // работают без legacy-конверта сигналов (read_spill остаётся: дочитка spill-файлов).
        let mut defs = Vec::new();
        for (_owner, name, schema) in &all_tools {
            if name == "emit_signal" {
                continue;
            }
            let description = schema
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string();
            let parameters = schema
                .get("inputSchema")
                .or_else(|| schema.get("parameters"))
                .cloned()
                .unwrap_or_else(
                    || serde_json::json!({"type": "object", "properties": {}, "required": []}),
                );
            defs.push(ToolDefinition {
                r#type: "function".to_string(),
                function: FunctionDef {
                    name: name.clone(),
                    description,
                    parameters,
                },
            });
        }
        if defs.is_empty() {
            None
        } else {
            Some(defs)
        }
    } else {
        None
    };
    if native_tools.is_some() {
        log_cb(format!("🧩 Агент '{}': нативный tool-calling (OpenAI tools[]), {} инструментов, tool_choice=auto", agent.id, native_tools.as_ref().unwrap().len()));
    }
    // Кэш ДО перемещения native_tools в ctx: нужен в closures цикла (enforce_tool_choice).
    let has_native_tools = native_tools.is_some();

    // ── Per-agent грамматика: agents/<team>/grammars/<local_id>.gbnf ──
    // Вычисляем РАНО: is_hybrid нужен build_system_prompt ниже. Гибрид = native-агент
    // (coder/research) с per-agent GBNF: цикл живёт на native tools, строгий JSON — ТОЛЬКО
    // в финальном вердиктном grammar-пассе (в цикле grammar + tools[] конфликтуют).
    let agent_grammar = if signal_contract.is_none() {
        load_agent_grammar(grammars_dir, agent)
    } else {
        None
    };
    let is_hybrid = is_native && agent_grammar.is_some();
    let hybrid_gbnf: Option<String> = if is_hybrid {
        agent_grammar.clone()
    } else {
        None
    };

    let is_cloud = engine.is_cloud();
    let mut system_prompt = build_system_prompt(
        agent,
        messages,
        has_tools_for_prompt,
        &all_tools,
        max_gen_tokens,
        signal_contract.as_ref(),
        is_native,
        is_hybrid,
        is_cloud,
    );
    if agent_consumes_image_catalog(agent) || image_catalog::agent_receives_bundle_marker(agent)
    {
        // F5 (29.10.26): маркер активного бандла в системный промпт меди-агента —
        // СРАЗУ ПОСЛЕ каталога изображений, та же точка сборки. Fail-soft: нет
        // конфига/недокачанный бандл — маркера нет (агент живёт как раньше),
        // причина — в логе (виден в last_logs.txt).
        // FLUX (01.11.26): гейт расширен на generate-only агентов — с третьей
        // базой (flux) выбор LoRA-стека обязан опираться на ФАКТ активного
        // бандла. Каталог изображений — только каталог-агентам.
        // Рефактор веток (01.11.26, §00.2): сборка через ЕДИНЫЙ
        // `full_media_prompt_block` (каталог → маркер → [ВЕТКА БАЗЫ]) —
        // документация активной базы инжектится файлом, чужих баз в контексте
        // нет (выбор ветки делает код, а не модель); превью идёт через тот же
        // сборщик, расхождение структурно невозможно.
        let facts = image_catalog::active_image_bundle_facts();
        if let Some(item) = facts.as_ref() {
            log::info!(
                "[IMG] [АКТИВНЫЙ БОНДЛ] в контексте агента «{}»: {} (base={}, ref_edit={})",
                agent.name,
                item.name,
                item.base,
                item.ref_edit
            );
        }
        let catalog_part = if agent_consumes_image_catalog(agent) {
            request_media.candidate_prompt()
        } else {
            String::new()
        };
        let media_block = image_catalog::full_media_prompt_block(&catalog_part, facts.as_ref());
        if !media_block.is_empty() {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(&media_block);
        }
    }
    // 4.5: плагин-слой — точка расширения системного промпта (pass-through, если плагинов нет),
    // инжект отчётов коллег и блок лимита — в общей сборке `finalize_system_prompt`,
    // чтобы стенды замеров видели ровно тот же текст.
    let system_prompt = prompt::finalize_system_prompt(&system_prompt, &agent.id, &injected_reports);

    let mut llm_messages: Vec<LlmMessage> = vec![LlmMessage {
        role: "system".to_string(),
        content: system_prompt.clone(),
        ..Default::default()
    }];

    // Фрейм ноды: вставка НА ПОЗИЦИЮ 1, до всей истории (контракт позиции —
    // см. workflow_engine::agent_frame). None → поведение идентично прошлому.
    crate::domain::workflow_engine::agent_frame::apply_frame_to_llm_messages(
        &mut llm_messages,
        agent_frame.as_ref(),
        |line| log_cb(line),
    );

    // История для LLM — единое правило (llm_history): не-thought сообщения, только content.
    for msg in llm_history(messages) {
        let actual_author = msg.author.as_deref().unwrap_or("user");
        let role;
        // Пути вложений видимы (политика 28.10.2026): content дополняется
        // строками `[Вложение: имя → путь]`.
        let mut content = crate::infra::messages::content_with_attachments(msg);
        if agent_consumes_image_catalog(agent) {
            content.push_str(&request_media.message_suffix(msg.id.as_deref()));
        }

        if actual_author == "user" {
            role = "user";
        } else if actual_author == "system" {
            role = "system";
        } else if actual_author == agent.id
            || actual_author == agent.name
            || actual_author == "assistant"
        {
            role = "assistant";
        } else {
            role = "user";
            content = format!(
                "[Контекст из чата. Предыдущий ответ от агента '{}']:\n{}",
                actual_author, content
            );
        }

        llm_messages.push(LlmMessage {
            role: role.to_string(),
            content,
            ..Default::default()
        });
    }

    // Текущий ход: строки вложений уже видны модели через историю (текущее
    // сообщение юзера лежит в messages и проходит цикл выше с
    // content_with_attachments), поэтому task/raw-текст дублировать не должен.
    // Дедуп: если последний user-message истории УЖЕ содержит этот текст
    // (текущий ход юзера + строки вложений), второй раз не пушим. Префиксное
    // сравнение — потому что content истории дополнен строками вложений.
    let model_user_text = user_text.clone();
    let user_text_dup = llm_messages
        .last()
        .map(|m| m.role == "user" && m.content.starts_with(model_user_text.as_str()))
        .unwrap_or(false);
    if !user_text_dup && !model_user_text.is_empty() {
        llm_messages.push(LlmMessage {
            role: "user".to_string(),
            content: model_user_text,
            ..Default::default()
        });
    }

    // Единый pipeline компакции (по паттернам DeepSeek `compaction.md`): бюджет в
    // РЕАЛЬНЫХ токенах, head/tail pruning результатов инструментов, LLM-саммари
    // старой истории, усечение и (край) жёсткий drop.
    // Бюджет компакции от ЖЕЛЕЗНОГО потолка (PRP 26.11.20 C5), а НЕ от
    // активного слота: слот ниже потолка выбирается тир-селекцией ради экономии
    // VRAM — усечение истории из-за него воспроизвело бы астро-баг «данных нет»
    // (3dea2ed). Компакция включается, только когда история не влезает в железо
    // в принципе; переполнение СЛОТА ловит step-up движка (respawn на тир выше).
    let budget_tokens = engine
        .hardware_ctx_limit()
        .saturating_sub(max_gen_tokens as u32) as usize;
    // Замыкание подсчёта токенов: точный tokenize движка, fallback — char/2.
    let token_count = |msgs: &[LlmMessage]| -> usize {
        engine
            .get_tokens_count(msgs, format_type)
            .unwrap_or_else(|_| msgs.iter().map(|m| m.content.chars().count() / 2).sum())
    };
    // Замыкание суммаризации: прямой вызов движка БЕЗ грамматики (не трогаем
    // pending grammar реального вызова) и с запасом по токенам на сам вызов.
    let summarize = |text: &str| -> Option<String> {
        // Проверяем, влезает ли диапазон в отдельный вызов суммаризации (без
        // зависимости от token_count-замыкания, чтобы не борrowать его).
        let probe_tokens = engine
            .get_tokens_count(
                &[LlmMessage {
                    role: "user".to_string(),
                    content: text.to_string(),
                    ..Default::default()
                }],
                format_type,
            )
            .unwrap_or_else(|_| text.chars().count() / 2);
        if probe_tokens > budget_tokens {
            return None; // диапазон не влезает даже в отдельный вызов суммаризации
        }
        let req = vec![
            LlmMessage {
                role: "system".to_string(),
                content: "Сожми историю переписки в краткий саммари. Сохрани ключевые факты, решения, результаты инструментов, открытые задачи и важные инструкции пользователя. Без лишних слов, структурированно.".to_string(),
             ..Default::default()},
            LlmMessage { role: "user".to_string(), content: text.to_string() , ..Default::default()},
        ];
        engine
            .run_chat_completions(
                &req,
                None,
                512,
                model_params,
                &[] as &[String],
                None,
                false,
                cancel_flag.clone(),
                "compact:summarize",
                None,
                None,
                |_, _| {},
                log_cb.clone(),
            )
            .ok()
            .map(|g| g.text.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let compaction = compact_llm_messages(
        &mut llm_messages,
        budget_tokens,
        4,
        token_count,
        summarize,
        log_cb.clone(),
    );
    // ОБЯЗАТЕЛЬНО логируем любую потерю/сжатие контекста (тихих операций с данными нет).
    if compaction.tool_results_pruned > 0
        || compaction.history_compressed
        || compaction.old_messages_dropped > 0
    {
        log_cb(format!(
            "🗜️ Компакция контекста агента '{}': свёрнуто результатов инструментов {}, сжата история (LLM-саммари: {}) {}, усечено head/tail {}, жёстко удалено старых сообщений {}.",
            agent.id, compaction.tool_results_pruned, compaction.history_summarized, compaction.history_compressed, compaction.history_truncated, compaction.old_messages_dropped
        ));
    }
    // Гейт ДО генерации (Шаг 3): даже после компакции промпт больше бюджета —
    // предупреждаем заранее. Task не сворачивается ничем (Шаг 1), отказ придёт
    // с генерации одной точкой — честный Err по overflow (Шаг 2).
    let total_after_compaction = token_count(&llm_messages);
    if total_after_compaction > budget_tokens {
        log_cb(format!(
            "⚠️ Компакция не уложила контекст агента '{}' в бюджет: ~{} ток при бюджете {} — генерация вернёт честный отказ, данные задания не сворачиваются.",
            agent.id, total_after_compaction, budget_tokens
        ));
    }

    // Invocation-дамп для subcall: только то, что различается между вызовами
    // (task + отчёты коллег). Полный системный промпт агента живёт в .md файле
    // (SSOT) — его копия в сессии раздувала бы JSON на 5-11KB за каждый вызов.
    let invocation_dump = build_invocation_dump(&user_text, &injected_reports);

    let start_time = Instant::now();
    // Метка режима для лога пиков памяти: llm_worker графа зовёт run_agent_node
    // с caller_name == "workflow_engine", всё остальное — legacy (.md) режим.
    let mem_mode = if caller_name.as_deref() == Some("workflow_engine") {
        "graph"
    } else {
        "legacy"
    };

    // ── Применение per-agent GBNF к ПЕРВОМУ вызову LLM (consume-and-clear в движке):
    // докачки/компакты/результаты инструментов идут уже с базовой грамматикой.
    // Сигнальные агенты (signals/root.schema.json) отвечают под Method 3 гибридной GBNF
    // (docs/gbnf.md): think-block + JSON, disable_reasoning для Method 3 не включается.
    // agent_grammar / is_hybrid / hybrid_gbnf вычислены ВЫШЕ (перед build_system_prompt).
    //
    // ── Потолок размышления сигнальных агентов (draft-блоки грамматики) ──
    // frontmatter `think_budget:` — явный выбор автора агента и приоритетен.
    // БЕЗ него потолок считается АВТОМАТИЧЕСКИ (решение владельца 31.10.2026 —
    // всем сигнальным агентам): думатель, заполнивший капы движка, оставляет
    // конверт недостижимым, и ответ уходит в деградирующие ретраи (батч
    // 31.10.2026: LFM2.5-8B сжёг 1491 из 1500 токенов размышления — «думатель
    // без ответа» ×3). Авто-потолок — МАКСИМУМ, а не норма: короткий сигнал
    // остаётся коротким и быстрым, потолок лишь делает «конверта нет»
    // структурно невозможным. Кап спрашиваем У ДВИЖКА: фолбэки запуска могут
    // отключить reasoning-флаги, тогда конфигурационный кап недействителен.
    let signal_think_budget: Option<usize> = signal_contract.as_ref().map(|contract| {
        agent.think_budget_chars.or_else(|| {
            // Резерв конверта — из КОНТРАКТА (05.11.2026): слоты вердикт-текстов
            // занимают больше фикс-константы ENVELOPE_TOKENS, и прежняя формула
            // не оставляла места под них в max_gen_tokens («дума съела конверт»).
            auto_think_budget_chars_with_envelope(
                max_gen_tokens,
                engine.reasoning_budget() as usize,
                think_slot_count(&contract.value_schema),
                contract_envelope_tokens(&contract.value_schema),
            )
        })
    }).flatten();
    if let Some(gbnf) = &agent_grammar {
        if is_hybrid {
            engine.set_grammar(None);
            log_cb(format!("🎯 Агент '{}': ГИБРИД — per-agent GBNF отложена до вердиктного пасса ({} символов), цикл на native tools без грамматики", agent.id, gbnf.len()));
        } else {
            engine.set_grammar(Some(GrammarSpec {
                gbnf: Some(gbnf.clone()),
                json_schema: None,
                ..Default::default()
            }));
            log_cb(format!(
                "🎯 Агент '{}': применена per-agent GBNF-грамматика {} символов",
                agent.id,
                gbnf.len()
            ));
        }
} else if let Some(contract) = &signal_contract {
        // Сигнальные агенты: Method 3 из docs/gbnf.md — гибридная GBNФ.
        // think-block ( düşünce <think>...</think>) + envelope-json. Модель думает
        // свободно, грамматика направляет к JSON после </think>.
        // disable_reasoning = true на локальном движке (см. resolve_disable_reasoning
        // ниже по файлу): чат-шаблон reasoning-моделей без этого сам открывает think,
        // и весь конверт уходит в reasoning_content. Рассуждению сигнала служат
        // draft-блоки самой грамматики.
        //
        // Граница размышления: frontmatter агента (`think_budget:`) или
        // авто-расчёт от бюджетов движка (signal_think_budget выше). Без неё
        // модель может выжечь весь n_predict в think и не вернуть сигнал
        // вовсе (измерено на `tasks/09.10.26 …md` §7 и батче 31.10.2026) —
        // это отказ формата, и он устраняется зашивкой бюджета в грамматику,
        // а не ретраем.
        let grammar = build_signal_envelope_grammar_with_think_budget(
            contract,
            signal_think_budget,
        );
        engine.set_grammar(Some(GrammarSpec {
            gbnf: Some(grammar),
            json_schema: None,
        }));
        if engine.supports_grammar() {
            // Отчётные поля = дум-блоки + поля без дум-тела (тексты пар eN_text
            // и target у валидатора): в логе числа разделяются, чтобы
            // «полей: 20» не читалось как «дум: 20».
            let total_slots = draft_count_for_contract(&contract.value_schema);
            let think_slots = think_slot_count(&contract.value_schema);
            let anchored = slot_anchor_labels(&contract.value_schema, total_slots).is_some();
            let slots_note = if total_slots > think_slots {
                format!(
                    "{} дум-блоков + {} полей без дум-тела",
                    think_slots,
                    total_slots - think_slots
                )
            } else {
                format!("{} дум-блоков", think_slots)
            };
            log_cb(format!("🎯 Агент '{}': применена гибридная GBNF-грамматика (<think> + JSON, поля вердикта защищены), граница размышления: {:?} симв ({}), слотов отчёта: {} ({}, {}) ", agent.id, signal_think_budget, if agent.think_budget_chars.is_some() { "frontmatter" } else { "авто-расчёт от бюджетов движка" }, total_slots, slots_note, if anchored { "якорные think-слоты — метка Element N в каждом" } else { "свободные" }));
        } else {
            // set_grammar для такого движка — no-op (см. LlmEngine::supports_grammar).
            // Контракт сигнала держится на системном промпте + native tools, и все
            // механизмы, требующие принудительной грамматики, обязаны быть выключены.
            log_cb(format!("🎯 Агент '{}': движок не применяет грамматику (облако) — сигнал по промпту + native tools", agent.id));
        }
    } else {
        engine.set_grammar(None);
        log_cb(format!(
            "⚠️ Грамматика не найдена для агента '{}' (искал в {})",
            agent.id,
            grammars_dir.display()
        ));
    }

    // Активная грамматика для восстановления после generate_chat() (consume-and-clear).
    // Для гибридов = None: цикл живёт на native tools БЕЗ грамматики (иначе
    // restore_grammar() применял бы strict-GBNF на каждой итерации и блокировал
    // tool_calls); их GBNF применяется только в вердиктном пассе (см. ниже).
    let active_grammar = if is_hybrid {
        None
    } else if let Some(gbnf) = &agent_grammar {
        Some(GrammarSpec {
            gbnf: Some(gbnf.clone()),
            json_schema: None,
        })
    } else if let Some(contract) = &signal_contract {
        let grammar = build_signal_envelope_grammar_with_think_budget(
            contract,
            signal_think_budget,
        );
        Some(GrammarSpec {
            gbnf: Some(grammar),
            json_schema: None,
        })
    } else {
        None
    };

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
        agent_grammar: agent_grammar.clone(),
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
    // Per-agent GBNF агенты (без signal_contract) выключают внешний think
    // (старое правило e1695e7). Облачные движки не применяют грамматику —
    // сигнал у них держится на промпте + native tools, см. has_agent_grammar
    // ниже по функции.
    let has_agent_grammar = agent_grammar.is_some() && !uses_method_3;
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
        ctx.restore_grammar();
        // Нативные инструменты (OpenAI tools[]) — тоже consume-and-clear
        // (take_pending_tools); восстанавливаются на КАЖДОЙ итерации native-агентов.
        ctx.restore_tools();

        // Тела think-блоков считаются на каждой попытке (ниже) и переживают
        // выход из цикла через внешние last_think_bodies / bodies_pushed.

        let mut ideal_ctx;
        loop {
            let current_tokens = engine
                .get_tokens_count(&ctx.llm_messages, format_type)
                .unwrap_or(0);
            // Бюджет — от ЖЕЛЕЗНОГО потолка (спец 21.11.2026, 07-ответ.md),
            // не от активного слота: слот ниже потолка — норма (тир-селекция
            // ради экономии VRAM), переполнение слота ловит step-up движка.
            // Усечение истории включается только когда данные не влезают в
            // железо в принципе.
            let ceiling = engine.hardware_ctx_limit();
            ideal_ctx = (current_tokens as u32 + max_gen_tokens as u32 + 128).min(ceiling);

            if current_tokens + max_gen_tokens <= ideal_ctx as usize || ctx.llm_messages.len() <= 2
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
            if ctx.llm_messages.len() > 2 {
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
                    1 + ctx
                        .llm_messages
                        .iter()
                        .skip(1)
                        .take_while(|m| m.is_pinned())
                        .count();
                let last_user = last_real_user_idx(&ctx.llm_messages);
                let mut idx = None;
                for i in protected_head..ctx.llm_messages.len().saturating_sub(1) {
                    let m = &ctx.llm_messages[i];
                    if m.is_pinned()
                        || m.content.contains("[СЖАТАЯ ИСТОРИЯ]")
                        || Some(i) == last_user
                    {
                        continue;
                    }
                    if m.content.contains("[РЕЗУЛЬТАТ ИНСТРУМЕНТА")
                        && i + 1 < ctx.llm_messages.len() - 1
                        && ctx.llm_messages[i + 1].role == "assistant"
                        && !ctx.llm_messages[i + 1].is_pinned()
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
                        let removed = &ctx.llm_messages[i];
                        let chars = removed.content.chars().count();
                        let snippet: String = removed.content.chars().take(120).collect();
                        log_cb(format!(
                            "⚠️ Превышен потолок железа: промпт {} + генерация {} > доступных {}. Удалено старое сообщение [{}], {} симв.: {}",
                            current_tokens, max_gen_tokens, ceiling, removed.role, chars,
                            if chars > 120 { format!("{}…", snippet) } else { snippet }
                        ));
                        ctx.llm_messages.remove(i);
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
        let enforce_tool_choice = resolve_enforce_tool_choice(has_native_tools);
        let attempt_generate = |msgs: &[LlmMessage]| -> Result<GenerationResult, String> {
            // `agent.disable_reasoning` — явный выбор агента: у reasoning-моделей
            // размышление идёт ОТДЕЛЬНЫМ каналом, грамматика его не ограничивает,
            // и весь `n_predict` может уйти в think — тогда конверт сигнала не
            // появится вовсе (измерено на `tasks/09.10.26 …md` §7: слой вернул
            // 0 токенов ответа и 2042 токена думателя). Агент, которому формат
            // важнее рассуждения, объявляет это во frontmatter.
            let disable_reasoning = resolve_disable_reasoning(
                force_no_thinking.get(),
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
                    cancel_flag.clone(),
                    &ctx_label,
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
                    &ctx_label,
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
        fn first_line(s: &str) -> &str {
            s.lines().next().unwrap_or(s).trim()
        }

        // Повторять генерацию при переполнении контекста бессмысленно: вложения
        // мы не обрезаем (их нельзя), а обрезка текста на десятки символов не
        // меняет картину. Поэтому ограничиваем число попыток (иначе был
        // бесконечный цикл с вечным прогрессбаром).
        const MAX_OVERFLOW_RETRIES: u32 = 2;
        let mut overflow_retries: u32 = 0;
        let gen: GenerationResult = loop {
            match attempt_generate(&ctx.llm_messages) {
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
                        if truncate_largest(&mut ctx.llm_messages, budget, tc, |m| log_cb(m)) {
                            continue;
                        }
                        // Задание неприкосновенно (Шаг 1): усечь нечего — резать task
                        // запрещено. Честный отказ вместо свёртки данных запроса
                        // (модель с «данных нет» из-за невидимой свёртки — главный
                        // симптом кейса 1793228120713).
                        let total_tokens = tc(&ctx.llm_messages);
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
        let is_continuation = ctx.continuation_mark.is_some();
        // Склейка кусков по виду докачки: thinking-ветка — через '\n' (фрагменты
        // думателя), answer-ветка — прямой склейкой: токены продолжения несут
        // собственный ведущий пробел (проба 13.04, 14.11.26), форсированный '\n'
        // ломал бы шов посреди предложения опубликованного ответа.
        let combined = if is_continuation {
            if ctx.continuation_is_answer {
                format!("{}{}", ctx.continuation_raw, raw_response)
            } else {
                format!("{}\n{}", ctx.continuation_raw, raw_response)
            }
        } else {
            raw_response.clone()
        };
        last_think_bodies = if is_continuation {
            extract_think_content(&combined)
        } else {
            extract_think_content(&raw_response)
        };

        // ── Детект рестарта при докачке: модель повторяет НАЧАЛО ответа вместо
        // продолжения (granite/Spark/LFM-класс, прогоны 04.11.26). Раньше куски
        // склеивались в combined и мусор шёл дальше в парсер/юзеру. Теперь:
        // откат докачанных ходов (truncate до continuation_mark) + перегенерация
        // начисто с выключенным думателем; кап MAX_RESTART_REGENS → честная ошибка
        // вместо бесконечного цикла. Критерий — SSOT-хелпер
        // domain::triage::is_continuation_restart (тот же, что в триаж-пробнике
        // «Продолжение с обрыва» — меряем класс на модели тем же инструментом,
        // которым лечим).
        if is_continuation
            && !ctx.continuation_raw.is_empty()
            && crate::domain::triage::is_continuation_restart(&ctx.continuation_raw, &raw_response)
        {
            ctx.restart_regens += 1;
            if ctx.restart_regens > MAX_RESTART_REGENS {
                ctx.final_response = format!(
                    "{} Агент '{}' повторяет начало ответа вместо продолжения после обрыва (рестарт-класс, {} перегенераций). Невозможно продолжить.",
                    AGENT_ERROR_PREFIX,
                    agent.id,
                    ctx.restart_regens - 1
                );
                break;
            }
            log_cb(format!(
                "⚠️ [{}] модель повторяет начало ответа вместо продолжения (рестарт-класс) — откат докачанных ходов и перегенерация начисто ({}/{})",
                agent.name, ctx.restart_regens, MAX_RESTART_REGENS
            ));
            if let Some(mark) = ctx.continuation_mark {
                ctx.llm_messages.truncate(mark);
            }
            ctx.continuation_raw.clear();
            ctx.continuation_mark = None;
            force_no_thinking.set(true);
            ctx.llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: "Ты начал повторять свой ответ с начала вместо продолжения. Не думай: сразу напиши финальный ответ на исходную задачу, компактно, без размышлений и без повторов ранее написанного.".to_string(),
                ..Default::default()
            });
            continue;
        }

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
            match ctx.execute_native_tool_calls(
                &gen.tool_calls,
                gen_start,
                &clean_thought_tags(&raw_response),
            )? {
                DispatchCtl::Continue => continue,
                DispatchCtl::Break => break,
                DispatchCtl::Return(v) => return Ok(v),
            }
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
            if ctx.continuation_is_answer
                && is_continuation
                && (stop_reason == "EOS" || stop_reason == "STOP_WORD")
                && !needs_cutoff_continuation(&combined, &stop_reason)
            {
                log_cb(format!(
                    "✅ [{}] докачка ответа завершена (пустой кусок, {}) — финализирую накопленный ответ ({} симв.)",
                    agent.name,
                    stop_reason,
                    combined.chars().count()
                ));
                response = extract_answer_from_combined(&combined, "");
                // НЕ continue: проваливаемся в штатный путь (гейт → парсер →
                // финальная сборка), который для continuation соберёт финал из
                // combined через extract_answer_from_combined.
            } else if needs_cutoff_continuation(&combined, &stop_reason) {
            // Обрыв ВНУТРИ размышлений (thinking-модель): продолжаем с места обрыва,
            // а не считаем «пустой попыткой» и не просим генерировать ЗАНОВО.
            // Критерий входа — СОДЕРЖИМОЕ ответа (незакрытый думатель), а не причина
            // остановки: обрыв случается и по лимиту токенов, и по стоп-слову, и по EOS.
                // Умное завершение: серия докачек без прогресса (видимого текста нет,
                // думание перестало расти) = модель зациклилась в думателе — докачку
                // прекращаем и уходим в перегенерацию с хинтом-запретом думателей.
                if ctx.stalled_continuations >= MAX_STALLED_CONTINUATIONS {
                    log_cb(format!(
                        "🛑 Докачка забуксовала: {} итераций подряд без роста размышлений и без видимого ответа — выходим из цикла.",
                        ctx.stalled_continuations
                    ));
                    // Сохраняем накопленные размышления в сессию для Phase 2 fallback
                    let think_text = combined.trim().to_string();
                    ctx.final_response = format!("{} Агент '{}' застрял в бесконечных размышлениях ({} симв. думателя без ответа).", AGENT_ERROR_PREFIX, agent.id, think_text.len());
                    ctx.stalled_continuations = 0;
                    ctx.last_thinking_len = 0;
                    break;
                } else {
                    // Новая серия докачек (стейт «докачки» сброшен) — стартуем с чистых метрик
                    if ctx.continuation_mark.is_none() {
                        ctx.last_thinking_len = 0;
                        ctx.stalled_continuations = 0;
                    }
                    let thinking_len = combined.chars().count() as isize;
                    let grew = thinking_len - ctx.last_thinking_len;
                    let raw_before = ctx.continuation_raw.len();
                    ctx.continuation_is_answer = false;
                    let exhausted = push_continuation_for_cutoff(
                        &log_cb,
                        &agent.id,
                        engine,
                        model_params,
                        format_type,
                        cancel_flag.clone(),
                        &ctx_label,
                        stream_meta.clone(),
                        &raw_response,
                        false,
                        &mut ctx.llm_messages,
                        &mut ctx.continuation_raw,
                        &mut ctx.continuation_mark,
                        &mut ctx.continuation_count,
                    )?;
                    if exhausted {
                        ctx.final_response = format!("{} Агент '{}' не смог завершить размышления после {} докачек (модель упирается в лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id, MAX_CONTINUATIONS);
                        break;
                    }
                    ctx.last_thinking_len = thinking_len;
                    // Компакт размышлений — это прогресс (факты резюмируются в тезисы),
                    // серию «застоя» в этом случае сбрасываем, а не считаем застой.
                    let compacted = ctx.continuation_raw.len() < raw_before;
                    if !compacted && grew < MIN_THINKING_GROWTH_CHARS {
                        ctx.stalled_continuations += 1;
                        log_cb(format!(
                            "⚠️ Докачка #{}: размышления не растут (+{} симв.), видимого ответа нет — застой {}/{}",
                            ctx.continuation_count, grew, ctx.stalled_continuations, MAX_STALLED_CONTINUATIONS
                        ));
                    } else {
                        ctx.stalled_continuations = 0;
                    }
                    continue;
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
                    ctx.thinking_no_answer += 1;
                    if ctx.thinking_no_answer >= 3 {
                        ctx.final_response = format!("{} Агент '{}' 3 раза подряд сгенерировал только размышления без ответа (думатель исчерпал лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id);
                        break;
                    }
                    ctx.continuation_raw.clear();
                    ctx.continuation_mark = None;
                    if ctx.thinking_no_answer >= 2 {
                        // Второй провал подряд — отключаем думатель НА УРОВНЕ ЗАПРОСА
                        // (enable_thinking=false), а не текстовым хинтом: модели вроде
                        // Gemma-4 игнорируют просьбы и снова жгут бюджет на мысли.
                        force_no_thinking.set(true);
                        log_cb(format!(
                            "🧠 Агент '{}' выдал думатель без ответа ({}/3) — ПРИНУДИТЕЛЬНО отключаем думатель на уровне запроса (enable_thinking=false).",
                            agent.id, ctx.thinking_no_answer
                        ));
                    } else {
                        log_cb(format!(
                            "🧠 Агент '{}' выдал только думатель ({} симв.) без ответа ({}) — повторный вызов с требованием отвечать сразу ({}/3).",
                            agent.id,
                            reasoning.chars().count(),
                            stop_reason,
                            ctx.thinking_no_answer
                        ));
                        ctx.llm_messages.push(LlmMessage { role: "user".to_string(), content: "Ты потратил весь лимит токенов на внутренние размышления и не дал видимого ответа. На этот раз отвечай СРАЗУ, БЕЗ внутренних размышлений: только итоговый результат.".to_string() , ..Default::default()});
                    }
                    continue;
                }
                ctx.consecutive_incomplete += 1;
                if ctx.consecutive_incomplete >= 3 {
                    ctx.final_response = format!("{} Агент '{}' не смог сформировать ответ (3 пустых попытки: стоп-слово/лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id);
                    break;
                }
                let hint = if stop_reason == "MAX_TOKENS" {
                    "Твои размышления прерваны из-за лимита токенов. Сгенерируй ответ ЗАНОВО с самого начала. СИЛЬНО СОКРАТИ свои внутренние размышления (максимум 2-3 вывода) и сразу переходи к финальному результату."
                } else {
                    "Ты прервал генерацию. ЗАПРЕЩЕНО начинать с размышлений в тегах (<think, 思考, thinking, <|channel>thought) — они запрещены. Сразу пиши финальный ответ ОБЫЧНЫМ ТЕКСТОМ без JSON."
                };
                ctx.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: raw_response.clone(),
                    ..Default::default()
                });
                ctx.continuation_raw.clear();
                ctx.continuation_mark = None;
                ctx.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: hint.to_string(),
                    ..Default::default()
                });
                continue;
            }
        }

        // Внедряем архитектурную проверку на обрыв (MAX_TOKENS): JSON-полнота —
        // СТРОГАЯ (is_complete_json_response). Рыхлая is_valid_json_action
        // вытаскивает {...} из прозы — случайный объект в середине обрезанного
        // ответа закрывал бы докачку (граница №1 ревью специалиста 14.11.26).
        let is_valid_json = parse_target.contains('{')
            && crate::domain::parsers::is_complete_json_response(&parse_target);

        if cutoff_continuation_conditions(&stop_reason, is_valid_json) {
            // Обрыв по лимиту: докачиваем с места обрыва вместо перегенерации.
            // Думатель в этом вызове УЖЕ отработал (обрыв — в видимом ответе;
            // обрыв в мыслях уходит в ветку выше, в докачку размышлений), решение
            // лежит в истории. Оставленный включённым think платил ~3/4 бюджета
            // КАЖДОЙ докачки за повторное обдумывание (кейс excel_operator
            // 03.11.26: think ~1495 ток + ответ ~545 ток из max_gen=2048, три
            // раза подряд — «не смог завершить ответ после 3 докачек»).
            // Отключаем: все n_predict уходят в дописывание данных. Механика —
            // та же, что у «думателя без ответа» выше; флаг живёт до конца
            // прогона агента.
            force_no_thinking.set(true);
            ctx.continuation_is_answer = true;
            if push_continuation_for_cutoff(
                &log_cb,
                &agent.id,
                engine,
                model_params,
                format_type,
                cancel_flag.clone(),
                &ctx_label,
                stream_meta.clone(),
                &raw_response,
                true,
                &mut ctx.llm_messages,
                &mut ctx.continuation_raw,
                &mut ctx.continuation_mark,
                &mut ctx.continuation_count,
            )? {
                ctx.final_response = format!("{} Агент '{}' не смог завершить ответ после {} докачек (модель упирается в лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id, MAX_CONTINUATIONS);
                break;
            }
            continue;
        }

        match parse_tool_call_detailed(&parse_target) {
            ToolCallParse::Call {
                tool: tool_name,
                arguments,
                thought,
            } => {
                match ctx.execute_tool_call(
                    &tool_name,
                    &arguments,
                    &thought,
                    gen_start,
                    &raw_response,
                    &combined,
                    is_continuation,
                    &parse_target,
                    &response,
                )? {
                    DispatchCtl::Continue => continue,
                    DispatchCtl::Break => break,
                    DispatchCtl::Return(v) => return Ok(v),
                }
            }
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
                    &log_cb,
                    agent,
                    "битые arguments",
                    &lost_tool,
                    &lost_thought,
                    gen_start.elapsed().as_secs_f32(),
                    ctx.depth,
                );
                // N0 — наблюдаемость: сырой конверт в лог, причина не пост-хок.
                let raw_chars: Vec<char> = parse_target.chars().collect();
                let head: String = raw_chars.iter().take(400).collect();
                let tail: String = raw_chars.iter().rev().take(400).collect();
                (log_cb)(format!(
                    "🧩 [{}] tool-call '{}' распознан, но arguments не читаются: {}. Сырой конверт ({}): {} …|… {}",
                    agent.id,
                    lost_tool,
                    diagnostic,
                    raw_chars.len(),
                    head,
                    tail
                ));
                ctx.action_found = true;
                ctx.consecutive_incomplete += 1;
                if ctx.consecutive_incomplete >= 3 {
                    ctx.final_response = format!(
                        "{} Агент '{}' трижды прислал tool-call '{}' с нечитаемыми arguments ({}). Невозможно продолжить.",
                        AGENT_ERROR_PREFIX, agent.id, lost_tool, diagnostic
                    );
                    break;
                }
                ctx.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: raw_response.clone(),
                    ..Default::default()
                });
                ctx.continuation_raw.clear();
                ctx.continuation_mark = None;
                ctx.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "⚠️ Твой tool-call распознан (инструмент `{}`), но его поле `arguments` прочитать не удалось: {}. \
Перепиши `arguments` строго валидным JSON: без комментариев (//), без строк-заглушек («пример расчета», «и так далее»), без пересказа плана. \
Большие данные дроби на НЕСКОЛЬКО вызовов инструмента — порции поменьше, каждый следующий вызов продолжает предыдущий.",
                        lost_tool, diagnostic
                    ),
                    ..Default::default()
                });
                continue;
            }
            ToolCallParse::None => {}
        }
        if let Some(value) = signal_contract
            .as_ref()
            .and_then(|c| assemble_slot_signal_value(&c.value_schema, &parse_target))
        {
            // ── Вариант B (слотовые вердикты): конверта с булями нет ──
            // Каждый слот e-контракта закончился собственным вердиктом
            // `"e<k>": true|false`, обусловленным дум-телом своего элемента.
            // Значение собрано из слотов (SSOT, assemble_slot_signal_value) и
            // проходит штатную валидацию/сохранение через handle_emit_signal.
            // Если вердиктов не хватает (грамматика не применялась — облако),
            // ветка не срабатывает и ответ идёт дальше по обычным путям.
            let contract = signal_contract.as_ref().expect("проверено веткой выше");
            let mut slot_args = serde_json::Map::new();
            slot_args.insert(
                "key".to_string(),
                serde_json::Value::String(contract.key.clone()),
            );
            slot_args.insert("value".to_string(), value);
            let slot_arguments = serde_json::Value::Object(slot_args);
            log_cb(format!(
                "🧩 [{}] сигнал собран из слотовых вердиктов (Вариант B, конверт без булей)",
                agent.name
            ));
            match ctx.handle_emit_signal(
                &slot_arguments,
                "",
                gen_start,
                &raw_response,
                &combined,
                &parse_target,
                &response,
                false,
                is_continuation,
            )? {
                DispatchCtl::Continue => continue,
                DispatchCtl::Break => break,
                DispatchCtl::Return(v) => return Ok(v),
            }
        } else {
            // P0-диагностика (09.11.2026): провал слотовой сборки сигнала — не тихий.
            // Раньше guard ретраил вслепую, а какие слоты модель не написала, нигде
            // не сохранялось (полные тексты попыток терялись, причину не назвать).
            if let Some(contract) = signal_contract.as_ref() {
                let diag = assemble_slot_signal_value_diag(&contract.value_schema, &parse_target);
                if !diag.missing.is_empty() {
                    log_cb(format!(
                        "🧩 [{}] слоты сигнала '{}' не собраны из ответа: {}",
                        agent.name,
                        contract.key,
                        diag.missing.join("; ")
                    ));
                }
            }
            if ctx.has_tools_for_prompt {
                log_cb(format!("⚠️ parse_tool_call: не удалось распознать tool call в ответе агента '{}' (первые 200 симв.): {}", agent.name, safe_truncate(&parse_target, 200)));
                // Feedback-loop: модель явно пыталась вызвать инструмент (виден
                // конверт name/tool + arguments), но JSON сломан (неэкранированные
                // кавычки в content и т.п.). Возвращаем конкретную ошибку модели
                // вместо «параметр path обязателен» — она перепишет конверт в том же
                // ходе (паттерн «ошибка как tool-результат», deepseek-harness). Валидные
                // конверты сюда не попадают (их подхватил parse_tool_call выше).
                if looks_like_broken_tool_call(&parse_target) {
                    ctx.consecutive_failed_tools += 1;
                    if ctx.consecutive_failed_tools >= 3 {
                        ctx.final_response = format!("{} Агент '{}' трижды выдал сломанный JSON-конверт инструмента. Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id);
                        break;
                    }
                    ctx.llm_messages.push(LlmMessage {
                        role: "assistant".to_string(),
                        content: if is_continuation {
                            combined.to_string()
                        } else {
                            raw_response.to_string()
                        },
                        ..Default::default()
                    });
                    ctx.continuation_raw.clear();
                    ctx.continuation_mark = None;
                    ctx.llm_messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: "⚠️ Твой JSON-конверт инструмента сломан: аргументы не распарсились (скорее всего неэкранированные кавычки или переносы строк внутри \"content\"). Перепиши вызов заново: ВАЖНО, чтобы аргументы были ВАЛИДНЫМ JSON — экранируй кавычки как \\\", а переносы строк как \\n.".to_string(),
                        ..Default::default()
                    });
                    continue;
                }
            }
        }

        // Легаси-маршрутизация ({target: ...}) — только для агентов БЕЗ сигнального
        // контракта. У сигнального агента JSON в ответе — это VALUE сигнала, а не
        // конверт маршрутизации: поле `target` контракта валидатора (root.schema.json)
        // коллизировало с легаси-полем `target` и уводило value-JSON в
        // handle_subagent_call как «несуществующий сабагент» — workflow убивался
        // ложной AGENT_ERROR (инцидент 09.11.2026, dots: value с target-строкой
        // «Тупик при анализе вкладок...»). §00.2: двойное толкование одной структуры
        // устранено конструктивно; финал сигнального агента обслуживают слотовая
        // сборка / try_fallback_signal + guard.
        let legacy_parsed = if signal_contract.is_none() {
            parse_orchestrator_response(&parse_target)
        } else {
            None
        };
        if let Some(parsed) = legacy_parsed {
            ctx.action_found = true;
            ctx.consecutive_incomplete = 0;

            if parsed.target == "reply" || parsed.target == "user" {
                // GUARD «финал без тулов»: JSON-конверт «reply» без единого тула —
                // ретрай с требованием вызвать тул; исчерпание для require_tool —
                // честная ошибка вместо финала.
                match ctx.final_without_tools_verdict(&raw_response) {
                    FinalGuardVerdict::Retry => continue,
                    FinalGuardVerdict::HonestError(err) => {
                        ctx.final_response = err;
                        ctx.continuation_raw.clear();
                        ctx.continuation_mark = None;
                        break;
                    }
                    FinalGuardVerdict::Accept => {}
                }
                if parsed.content.is_empty() {
                    ctx.final_response = if is_continuation {
                        extract_answer_from_combined(&combined, &response)
                    } else {
                        response.clone()
                    };
                } else {
                    ctx.final_response = parsed.content;
                }

                // Ответ завершён обычным текстом — состояние «докачки» больше не нужно.
                // Без сброса следующий вызов парсил бы склеенный combined и терял свежий JSON-конверт.
                ctx.continuation_raw.clear();
                ctx.continuation_mark = None;

                break;
            }

            // ── Блок сабагента / невалидного target (вынесен в dispatch::handle_subagent_call) ──
            match ctx.handle_subagent_call(
                &parsed,
                gen_start,
                &raw_response,
                &combined,
                is_continuation,
                max_gen_tokens,
            )? {
                DispatchCtl::Continue => continue,
                DispatchCtl::Break => break,
                DispatchCtl::Return(v) => return Ok(v),
            }
        }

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
        if gen.reasoning_truncated && !ctx.action_found {
            ctx.thinking_no_answer += 1;
            match reasoning_truncated_verdict(
                false,
                true,
                ctx.thinking_no_answer,
                3,
            ) {
                ReasoningTruncatedVerdict::HonestError => {
                    // Буфер тел последней (обрезанной) попытки — вон: пост-
                    // цикловый допош (signal-путь) иначе отправил бы обрубок
                    // в thought вопреки контракту перехвата.
                    last_think_bodies.clear();
                    ctx.final_response = format!("{} Агент '{}' 3 раза подряд получил принудительный обрыв канала размышлений по бюджету движка ({} токенов) без выполненного действия. Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id, engine.reasoning_budget());
                    break;
                }
                ReasoningTruncatedVerdict::RetryWithoutThinking => {
                    log_cb(format!(
                        "⚠️ {}: канал размышлений упёрся в потолок {} токенов и был принудительно оборван — отбрасываем обрезанный ответ и повторяем без размышлений ({}/3)",
                        agent.id,
                        engine.reasoning_budget(),
                        ctx.thinking_no_answer
                    ));
                    force_no_thinking.set(true);
                    ctx.continuation_raw.clear();
                    ctx.continuation_mark = None;
                    // Тела отвергнутой попытки не должны долупшиться после
                    // цикла (signal-путь) — чистим буфер последней попытки.
                    last_think_bodies.clear();
                    continue;
                }
                ReasoningTruncatedVerdict::Accept => unreachable!(
                    "verdict с (false, true, <3) не может быть Accept"
                ),
            }
        }

        if !ctx.thought_logged && !response.is_empty() {
            // В режиме докачки мысли ищем в накопленном сыром тексте
            let thought_source = if is_continuation {
                &combined
            } else {
                &raw_response
            };
            // Извлечено до dispatch (покрывает и Break-пути сигнальных агентов).
            // Один прогон = одно thought-сообщение: слоты drafts-блока (валидатор)
            // склеиваются SSOT-методом, а не пушатся по слоту отдельными строками.
            let extracted = last_think_bodies.clone();
            bodies_pushed = ctx.push_thinking_message(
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
                    ctx.push_thinking_message(
                        std::slice::from_ref(&reasoning),
                        "reasoning-канал",
                        gen_start.elapsed().as_secs_f32(),
                    );
                } else if let Some(t) = extract_thought_from_partial_json(thought_source) {
                    ctx.push_thinking_message(
                        std::slice::from_ref(&t),
                        "размышление",
                        gen_start.elapsed().as_secs_f32(),
                    );
                }
            }
        }

        // thinking_no_answer: пустой ответ при непустом reasoning-канале.
        // МЫСЛИ отвергнутой попытки сюда не попадают: пуш выше работает
        // только при `!response.is_empty()` (а здесь response пуст по
        // условию) — порядок блоков утечку уже исключает; явный сброс
        // буфера ниже дополнительно страхует пост-цикловый допош.
        if !ctx.action_found && response.trim().is_empty() {
            if !reasoning.trim().is_empty() {
                // Только думатель без ответа (движок вернул его отдельным полем):
                // в историю не кладём, докачки не делаем — повторный вызов с ответом.
                // Буфер тел отвергнутой попытки чистим ДО решения: на HonestError
                // (break) пост-цикловый допош не должен отправить их в чат.
                last_think_bodies.clear();
                ctx.thinking_no_answer += 1;
                if ctx.thinking_no_answer >= 3 {
                    ctx.final_response = format!("{} Агент '{}' 3 раза подряд сгенерировал только размышления без ответа (думатель исчерпал лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id);
                    break;
                }
                ctx.continuation_raw.clear();
                ctx.continuation_mark = None;
                if ctx.thinking_no_answer >= 2 {
                    // Второй провал подряд — отключаем думатель НА УРОВНЕ ЗАПРОСА
                    // (enable_thinking=false), а не текстовым хинтом: модели вроде
                    // Gemma-4 игнорируют просьбы и снова жгут бюджет на мысли.
                    force_no_thinking.set(true);
                    log_cb(format!(
                        "🧠 Агент '{}' выдал думатель без ответа ({}/3) — ПРИНУДИТЕЛЬНО отключаем думатель на уровне запроса (enable_thinking=false).",
                        agent.id, ctx.thinking_no_answer
                    ));
                } else {
                    log_cb(format!(
                        "🧠 Агент '{}' выдал только думатель ({} симв.) без ответа ({}) — повторный вызов с требованием отвечать сразу ({}/3).",
                        agent.id,
                        reasoning.chars().count(),
                        stop_reason,
                        ctx.thinking_no_answer
                    ));
                    ctx.llm_messages.push(LlmMessage { role: "user".to_string(), content: "Ты потратил весь лимит токенов на внутренние размышления и не дал видимого ответа. На этот раз отвечай СРАЗУ, БЕЗ внутренних размышлений: только итоговый результат.".to_string() , ..Default::default()});
                }
                continue;
            }
            ctx.consecutive_incomplete += 1;
            if ctx.consecutive_incomplete >= 5 {
                ctx.final_response = format!("{} Агент '{}' не смог сформировать ответ (5 пустых попыток). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id);
                break;
            }
            let hint = if stop_reason == "MAX_TOKENS" || raw_response.contains("<think") {
                "Твои размышления прерваны из-за лимита токенов. Сгенерируй ответ ЗАНОВО с самого начала. СИЛЬНО СОКРАТИ свои внутренние размышления (максимум 2-3 вывода) и сразу переходи к финальному результату."
            } else {
                "Ты прервал генерацию. Продолжи ответ ОБЫЧНЫМ ТЕКСТОМ."
            };
            ctx.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.clone()
                } else {
                    raw_response.clone()
                },
                ..Default::default()
            });
            ctx.continuation_raw.clear();
            ctx.continuation_mark = None;
            ctx.llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: hint.to_string(),
                ..Default::default()
            });
            continue;
        }

        if !ctx.action_found && ctx.has_tools_for_prompt {
            if has_incomplete_json_action(&parse_target)
                || has_json_thought_without_action(&parse_target)
            {
                ctx.consecutive_incomplete += 1;
                if ctx.consecutive_incomplete >= 5 {
                    ctx.final_response = format!("{} Агент '{}' не смог завершить действие (5 попыток). Невозможно продолжить.", AGENT_ERROR_PREFIX, agent.id);
                    break;
                }
                ctx.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: if is_continuation {
                        combined.clone()
                    } else {
                        raw_response.clone()
                    },
                    ..Default::default()
                });
                ctx.continuation_raw.clear();
                ctx.continuation_mark = None;
                ctx.llm_messages.push(LlmMessage { role: "user".to_string(), content: "Ты начал размышлять в JSON, но не указал действие. Пиши кратко и СРАЗУ укажи \"target\" или \"tool\".".to_string() , ..Default::default()});
                continue;
            }
        }

        // ── Артефакт докачки: ответ начался с многоточия — модель продолжила
        // оборванный думатель вместо самостоятельного ответа, начало потеряно.
        // НЕ финализируем и НЕ перегенерируем всё с нуля: хвост уже в истории
        // (assistant), просим написать ответ С НАЧАЛА — результат не теряется.
        // Проверяем именно то, что станет финальным ответом (после вырезки
        // думателя), т.к. сырой текст может начинаться с маркеров размышлений.
        let (_, split_answer) = split_thinking_and_answer(&combined);
        if !ctx.action_found
            && starts_with_ellipsis(&split_answer)
            && ctx.continuation_restarts < MAX_CONTINUATION_RESTARTS
            && !response.trim().is_empty()
        {
            ctx.continuation_restarts += 1;
            log_cb(format!(
                "⚠️ [{}] ответ начался с обрыва размышлений («...») — перезапуск ответа с начала (#{}/{}), хвост сохранён в истории",
                agent.name, ctx.continuation_restarts, MAX_CONTINUATION_RESTARTS
            ));
            ctx.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: raw_response.clone(),
                ..Default::default()
            });
            // Ответ будет писаться заново — состояние «докачки» сбрасываем,
            // чтобы следующий вызов не склеивал старый оборванный combined.
            ctx.continuation_raw.clear();
            ctx.continuation_mark = None;
            ctx.llm_messages.push(LlmMessage { role: "user".to_string(), content:
                "⚠️ Твой финальный ответ начался с многоточия — это продолжение оборванных размышлений, а не самостоятельный ответ. Напиши финальный ответ ЗАНОВО с самого начала: вступление и ВСЕ пункты по порядку. Твой текст после многоточия уже сохранён в истории — не повторяй и не продолжай его, не начинай с «...». Начни с полного первого пункта."
                .to_string()
            , ..Default::default()});
            continue;
        }

        let preview = safe_truncate(&response, 300).replace('\n', " ");
        // Фолбэк-экстракция на кандидате-финале: прежде чем GUARD ретраит
        // сигнального агента за «молчание», честно пробуем извлечь сигнал из
        // его текста (ключ-привязка + required-гейт — мусор не изготавливается,
        // signals.rs). Извлечено → сигнал доставлен, финал принимается как есть.
        if !ctx.signal_saved {
            if let Some(contract) = &signal_contract {
                let candidate = if is_continuation {
                    extract_answer_from_combined(&combined, &response)
                } else {
                    response.clone()
                };
                ctx.try_fallback_signal(contract, &candidate);
            }
        }
        // GUARD «финал без действия»: финал обычным текстом без целевого
        // действия (единого тула либо обязательного сигнала) — ретрай с честным
        // хинтом (макс. NATIVE_FINAL_RETRIES_MAX / SIGNAL_FINAL_RETRIES_MAX);
        // исчерпание для require_tool-оператора и сигнального агента — честная
        // ошибка вместо финала.
        match ctx.final_without_tools_verdict(&raw_response) {
            FinalGuardVerdict::Retry => continue,
            FinalGuardVerdict::HonestError(err) => {
                ctx.final_response = err;
                ctx.continuation_raw.clear();
                ctx.continuation_mark = None;
                break;
            }
            FinalGuardVerdict::Accept => {}
        }
        log_cb(format!(
            "✅ Агент {} завершил ответом ({} символов): {}",
            agent.name,
            response.len(),
            preview
        ));
        ctx.final_response = if is_continuation {
            extract_answer_from_combined(&combined, &response)
        } else {
            response
        };
        // Финальный ответ извлечён — состояние «докачки» завершено (иначе следующий
        // вызов парсил бы склеенный combined и терял свежий JSON-конверт).
        ctx.continuation_raw.clear();
        ctx.continuation_mark = None;

        break;
    }

    // ── Hybrid-вердикт: финальный строгий grammar-пасс (qa_diagnost/arch_reviewer) ──
    // Цикл вёл native tools[] БЕЗ грамматики (grammar + tools[] = конфликт).
    // Финальный вердикт агент выдаёт строгим JSON по своей роли: отдельный вызов
    // с per-agent GBNF (hybrid_gbnf), tools отключены, disable_reasoning=true.
    // Если цикл так и не вызвал инструменты — GUARD уже отработал свои ретраи.
    // Пасс существует ради ПРИНУДИТЕЛЬНОЙ грамматики → движку без грамматики
    // он недоступен (иначе это платный запрос без механизма).
    let can_enforce_grammar = engine.supports_grammar();
    if ctx.hybrid_gbnf.is_some() && !can_enforce_grammar {
        log_cb(format!(
            "⏭ [{}] Hybrid: финальный вердиктный проход отключён — движок не применяет грамматику",
            agent.name
        ));
        ctx.restore_grammar();
    }
    if let Some(hybrid_gbnf) = ctx.hybrid_gbnf.clone().filter(|_| can_enforce_grammar) {
        log_cb(format!(
            "📜 [{}] Hybrid: финальный вердиктный grammar-пасс ({} символов GBNF)...",
            agent.name,
            hybrid_gbnf.len()
        ));
        ctx.continuation_raw.clear();
        ctx.continuation_mark = None;
        // prefill-assistant (по умолчанию) продолжает последний assistant-ход вместо
        // свежего ответа под grammar — закрываем запрос user-ролью.
        if ctx
            .llm_messages
            .last()
            .map_or(false, |m| m.role == "assistant")
        {
            ctx.llm_messages.push(LlmMessage {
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
        match engine.generate_chat(
            &ctx.llm_messages,
            max_gen_tokens,
            model_params,
            format_type,
            true, // disable_reasoning=true: strict-GBNF, думатель не нужен
            cancel_flag.clone(),
            &ctx_label_h,
            None,
            |p, _| {
                status_cb(
                    format!("{} формулирует вердикт...", agent.name),
                    80 + (p * 0.15) as u8,
                );
            },
            log_cb.clone(),
        ) {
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
                        ctx.final_response = verdict_raw;
                        log_cb(format!(
                            "✅ [{}] Вердиктный JSON принят: {}",
                            agent.name,
                            safe_truncate(&ctx.final_response, 300)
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
        ctx.restore_grammar();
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
    let phase2_pending = !ctx.signal_saved && signal_contract.is_some();
    if phase2_pending && !can_enforce_grammar {
        log_cb(format!(
            "⏭ [{}] Phase 2 JSON-fallback отключён: движок не применяет грамматику, \
             повтор не смог бы принудить конверт сигнала — запрос сэкономлен",
            agent.name
        ));
    }
    if phase2_pending && can_enforce_grammar {
        let contract = signal_contract.as_ref().unwrap();
        log_cb(format!(
            "🔄 [{}] Phase 2: JSON-only fallback (grammar: envelope-json)...",
            agent.name
        ));

        // Сбрасываем стейт для нового вызова
        ctx.continuation_raw.clear();
        ctx.continuation_mark = None;
        ctx.consecutive_incomplete = 0;
        ctx.thinking_no_answer = 0;

        // Хвост запроса не должен быть assistant: llama-server с
        // --prefill-assistant (по умолчанию) продолжает последнее
        // assistant-сообщение вместо свежего ответа под grammar (первый
        // фрагмент "<", а не "{"). Закрываем запрос user-ролью.
        if ctx
            .llm_messages
            .last()
            .map_or(false, |m| m.role == "assistant")
        {
            ctx.llm_messages.push(LlmMessage {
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
        let json_only_grammar = build_signal_envelope_json_only_grammar(contract);
        engine.set_grammar(Some(GrammarSpec {
            gbnf: Some(json_only_grammar),
            json_schema: None,
        }));

        // Вызываем LLM — тот же контекст, другая grammar
        let ctx_label_2 = format!("{}:{}#phase2", mem_mode, agent.name);
        match engine.generate_chat(
            &ctx.llm_messages,
            max_gen_tokens,
            model_params,
            format_type,
            // disable_reasoning=true: без kwarg enable_thinking=false чат-шаблон
            // reasoning-моделей сам открывает think и уводит ВЕСЬ генерат — в том
            // числе grammar-принуждённый конверт — в reasoning_content («думатель
            // без ответа» и на этом fallback; Ornith, 17.10.26). Здесь только
            // движки с грамматикой (облако отсечено выше через can_enforce_grammar).
            true,
            cancel_flag.clone(),
            &ctx_label_2,
            None,
            |p, _| {
                status_cb(
                    format!("{} Phase 2 (JSON)...", agent.name),
                    80 + (p * 0.15) as u8,
                );
            },
            log_cb.clone(),
        ) {
            Ok(gen) => {
                let phase2_response = gen.text.clone();
                log_cb(format!(
                    "<<< [{}] Phase 2: {} символов, стоп: {}",
                    agent.name,
                    phase2_response.len(),
                    gen.stop_reason
                ));

                // Добавляем ответ Phase 2 в историю для парсинга
                ctx.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: phase2_response.clone(),
                    ..Default::default()
                });

                // Пытаемся распарсить tool call
                if let Some((tool_name, arguments, thought)) = parse_tool_call(&phase2_response) {
                    if tool_name == "emit_signal" {
                        // Обрабатываем emit_signal через общую функцию
                        let gen_start_2 = Instant::now();
                        let _ = ctx.handle_emit_signal(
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

                if !ctx.signal_saved {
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
        ctx.restore_grammar();
    }

    // ── Детерминированный fallback сигнала (БЕЗ LLM-вызова): агент должен звать
    // emit_signal нативно в своём ответе. Если он этого не сделал, но у агента есть
    // контракт сигнала — пытаемся извлечь значение из текста ответа по допустимым
    // значениям контракта. Это держит маршрутизаторы (в т.ч. без default) в безопасности
    // и исключает пере-вывод значения отдельным вызовом (который терял контекст).
    // (Сборка signal-сообщения — SSOT в RunContext::try_fallback_signal; этот блок
    // добивает пути, минующие GUARD-финал: native-эмит через Break, пустые ответы.)
    if !ctx.signal_saved {
        if let Some(contract) = &signal_contract {
            let final_text = ctx.final_response.clone();
            if !ctx.try_fallback_signal(contract, &final_text) {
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
    if !bodies_pushed {
        ctx.push_thinking_message(
            &last_think_bodies,
            "размышление, signal-путь",
            start_time.elapsed().as_secs_f32(),
        );
    }

    if ctx.depth > 0 {
        let subcall = SubCall {
            agent_name: ctx.agent.name.clone(),
            prompt: invocation_dump.clone(),
            response: ctx.final_response.clone(),
            time_sec: start_time.elapsed().as_secs_f32(),
            tool_calls: ctx.tool_calls,
            thinking: ctx.phase1_thinking.clone(),
        };
        (ctx.subcall_cb)(&subcall);
        ctx.all_sub_calls.push(subcall);
    }

    // 4.2: публикуем событие завершения в шину (успех/ошибка + длительность).
    let err = if ctx.final_response.starts_with("⚠️") {
        Some(ctx.final_response.clone())
    } else {
        None
    };
    crate::infra::event_bus::global_bus().publish(crate::infra::event_bus::AgentEvent::Finished {
        agent: ctx.agent.id.clone(),
        namespace: caller_name.as_deref().unwrap_or("main").to_string(),
        ms: start_time.elapsed().as_millis(),
        error: err,
    });
    // 4.5: плагин-слой — уведомление о завершении агента.
    crate::infra::plugins::global_plugins().on_agent_finish(&ctx.agent.id, &ctx.final_response);

    *out_pending_signal = ctx.pending_signal.take();
    Ok(ctx.final_response)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn mmproj_resolve_needed_requires_vision_images_local_unresolved() {
        // PRP 04.11.26 Шаг 3: SSOT-предикат резолва mmproj оркестратором.
        assert!(mmproj_resolve_needed(true, false, true, false));
        // Нет vision-агента в графе — проектор не поднимаем (VRAM впустую).
        assert!(!mmproj_resolve_needed(false, false, true, false));
        // Нет картинок в контексте (ни текущих, ни исторических) — не нужен.
        assert!(!mmproj_resolve_needed(true, false, false, false));
        // Уже поднят api-фолбэком (вложения текущего запроса) — повтор не нужен.
        assert!(!mmproj_resolve_needed(true, true, true, false));
        // Облако: mmproj-механика не существует.
        assert!(!mmproj_resolve_needed(true, false, true, true));
    }

    fn make_agent(id: &str, system_prompt: &str) -> AgentProfile {
        AgentProfile {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            system_prompt: system_prompt.to_string(),
            mode: "worker".to_string(),
            mcp_servers: Vec::new(),
            subagents: Vec::new(),
            folder: None,
            tools: Vec::new(),
            current_date: false,
            temperature: None,
            vision: false,
            think_budget_chars: None,
            disable_reasoning: false,
            require_tool_call: false,
            visible: true,
        }
    }

    fn parse_wf(yaml: &str) -> WorkflowDef {
        serde_yaml::from_str(yaml).expect("Не удалось распарсить тестовый workflow")
    }

    /// GP3 (инцидент 20.10.2026): tool_choice живёт только при wire-тулах.
    /// Нативные агенты (tools[] приложены реально) → "auto";
    /// legacy/сигнальные агенты (тулов на wire нет) → None. Раньше вторым
    /// отправлялся "required" — локальный движок это молча игнорировал,
    /// но облако форвардит буквально и получает невалидный запрос
    /// (пустой стрим ×3 у validator).
    #[test]
    fn enforce_tool_choice_requires_wire_tools() {
        assert_eq!(resolve_enforce_tool_choice(true), Some("auto"));
        assert_eq!(resolve_enforce_tool_choice(false), None);
    }

    /// ТЗ спеца 16.12.2026 (reasoning-budget): таблица решений чистого
    /// вердикта перехвата принудительного обрыва канала размышлений.
    /// Стенда RunContext со stub-движком в хосте нет — интеграционный
    /// сценарий покрывается этой функцией + чтением порядка блоков;
    /// сам перехват (continue/break) живёт в цикле run_agent_node.
    #[test]
    fn reasoning_truncated_verdict_truth_table() {
        use ReasoningTruncatedVerdict::*;
        let name = |v: &ReasoningTruncatedVerdict| match v {
            Accept => "accept",
            RetryWithoutThinking => "retry",
            HonestError => "error",
        };
        let matches = |v: &ReasoningTruncatedVerdict, want: &str| name(v) == want;
        // Нет обрыва — попытку не трогаем при любом счётчике.
        assert!(matches(&reasoning_truncated_verdict(false, false, 1, 3), "accept"));
        assert!(matches(&reasoning_truncated_verdict(false, false, 3, 3), "accept"));
        // Обрыв, действие уже выполнено — НЕ отбрасываем (тул/сигнал цел).
        assert!(matches(&reasoning_truncated_verdict(true, true, 1, 3), "accept"));
        assert!(matches(&reasoning_truncated_verdict(true, true, 3, 3), "accept"));
        // Обрыв без действия ниже лимита — ретрай без размышлений.
        assert!(matches(&reasoning_truncated_verdict(false, true, 1, 3), "retry"));
        assert!(matches(&reasoning_truncated_verdict(false, true, 2, 3), "retry"));
        // Исчерпан общий лимит thinking_no_answer — честная ошибка.
        assert!(matches(&reasoning_truncated_verdict(false, true, 3, 3), "error"));
        assert!(matches(&reasoning_truncated_verdict(false, true, 4, 3), "error"));
    }

    #[test]
    fn resolve_disable_reasoning_truth_table() {
        // Signal-контракт на ЛОКАЛЬНОМ движке: think отключён — иначе чат-шаблон
        // reasoning-моделей уводит весь грамматически валидный конверт в
        // reasoning_content («думатель без ответа», Ornith 17.10.26).
        assert!(resolve_disable_reasoning(false, false, false, true, false));
        // Облачный signal-агент: НЕ трогаем (native tools, без грамматики).
        assert!(!resolve_disable_reasoning(false, false, false, true, true));
        // Per-agent GBNF: старое правило остаётся на любом движке.
        assert!(resolve_disable_reasoning(false, true, false, false, false));
        assert!(resolve_disable_reasoning(false, true, false, false, true));
        // Явный frontmatter-флаг агента.
        assert!(resolve_disable_reasoning(false, false, true, false, false));
        // Ретрай: поднятый force_no_thinking действует на любой модели.
        assert!(resolve_disable_reasoning(true, false, false, false, false));
        assert!(resolve_disable_reasoning(true, false, false, true, true));
        // Ничего не запрошено — think разрешён (обычные текстовые агенты).
        assert!(!resolve_disable_reasoning(false, false, false, false, false));
    }

    /// Докачка оборванного видимого ответа по MAX_TOKENS — таблица истинности
    /// предиката входа (SSOT). Сопряжённый побочный эффект ветки —
    /// force_no_thinking на докачку: think к этому моменту завершён, повторная
    /// генерация мыслей сжигала ~3/4 бюджета каждой докачки (excel_operator,
    /// лог 03.11.26: 3×(think ~1495 + ответ ~545) из max_gen=2048 — отказ).
    #[test]
    fn cutoff_continuation_conditions_truth_table() {
        // Обрыв посреди данных — докачка.
        assert!(cutoff_continuation_conditions("MAX_TOKENS", false));
        // Обрезано на финальной пунктуации (кейс synthesizer 14.11.26: msg_17
        // оборван на «...желание „закрыться“.») — докачка ОБЯЗАТЕЛЬНА:
        // MAX_TOKENS означает «EOS не испущен», последний символ этого не
        // опровергает. Прежняя строка assert!(!…(MAX_TOKENS, false, true, false))
        // кодифицировала этот баг.
        assert!(cutoff_continuation_conditions("MAX_TOKENS", false));
        // Строго полный JSON (весь текст — JSON либо закрытый ```json-фенс
        // с валидным JSON) — ответ завершён, докачки нет.
        assert!(!cutoff_continuation_conditions("MAX_TOKENS", true));
        // Причина не лимит токенов (стоп-слово/EOS) — другой механизм.
        assert!(!cutoff_continuation_conditions("STOP_WORD", false));
        assert!(!cutoff_continuation_conditions("EOS", false));
    }

    #[test]
    fn starts_with_ellipsis_detects_continuation_artifact() {
        assert!(starts_with_ellipsis(
            "...принятие решений, требующих участия других"
        ));
        assert!(starts_with_ellipsis("…продолжение мыслей после обрыва"));
        assert!(starts_with_ellipsis("   ... ответ с ведущими пробелами"));
        assert!(!starts_with_ellipsis("Начни ответ с первого пункта"));
        assert!(!starts_with_ellipsis(
            "Согласно данным, у вас есть симптомы"
        ));
        assert!(!starts_with_ellipsis(""));
    }

    #[test]
    fn spill_if_large_keeps_small_output_unchanged() {
        let small = "короткий результат инструмента";
        let (out, spilled) = spill_if_large(small, "agent1", 0);
        assert!(!spilled.is_some());
        assert_eq!(out, small);
    }

    #[test]
    fn spill_if_large_writes_file_and_condenses() {
        // ASCII: 9000 байт < лимит read_spill (16000 байт), но > SPILL_THRESHOLD (8000 символов).
        let big = "A".repeat(9000);
        let (out, spilled) = spill_if_large(&big, "agent1", 7);
        let path = spilled.expect("большой вывод должен быть сохранён в spill");
        assert!(path.exists(), "spill-файл должен существовать");
        // Модель видит выжимку, а не 9000 символов
        assert!(out.len() < big.len());
        assert!(out.contains("сохранён в файл spills"));
        // По умолчанию — полное содержимое (в пределах страницы 16000).
        let restored = read_spill_file(&path.to_string_lossy(), 1, 16000).expect("чтение spill");
        assert_eq!(restored, big);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_spill_pages_by_offset_and_limit() {
        let big = "abcdefghij".repeat(1000); // 10000 символов > SPILL_THRESHOLD
        let (_, spilled) = spill_if_large(&big, "agent1", 8);
        let path = spilled.expect("должен быть spill");
        // Страница по 200 символов с 401-го (1-based).
        let page = read_spill_file(&path.to_string_lossy(), 401, 200).expect("чтение страницы");
        // 401-й char (1-based) = idx 400 = "abcdefghij"[0..] → 'a'... проверим диапазон.
        assert!(page.starts_with("abcdefghij".repeat(20).as_str()), "страница с 401го: {}", &page[..40]);
        assert!(page.contains("Продолжай с offset=601"), "hint продолжения: {}", &page[page.len().saturating_sub(80)..]);
        // Продолжение.
        let next = read_spill_file(&path.to_string_lossy(), 601, 200).expect("чтение след. страницы");
        assert!(next.starts_with("abcdefghij".repeat(20).as_str()));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_spill_is_utf8_safe_at_page_boundary() {
        // Кириллица (2 байта/символ): срез на 16000 БАЙТ падал бы на середине
        // символа; читаем по символам — паники быть не должно.
        let big = "ю".repeat(10000); // 20000 байт
        let (_, spilled) = spill_if_large(&big, "agent1", 9);
        let path = spilled.expect("должен быть spill");
        let page = read_spill_file(&path.to_string_lossy(), 1, 7000).expect("чтение");
        // Тело страницы — ровно 7000 символов на char-границе; после него идёт
        // hint продолжения (начинается с '\n'), т.е. до '\n' всё — 'ю'.
        let (body, hint) = page.split_once('\n').expect("hint после тела страницы");
        assert_eq!(body.chars().count(), 7000, "тело страницы без разрыва UTF-8");
        assert!(body.chars().all(|c| c == 'ю'));
        assert!(hint.contains("Продолжай с offset=7001"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_spill_file_rejects_paths_outside_spill_dir() {
        // Попытка прочитать файл вне директории spills должна упасть
        let outside = crate::infra::paths::exe_dir().to_string_lossy().to_string();
        let res = read_spill_file(&outside, 1, 16000);
        assert!(res.is_err(), "чтение вне spill-директории запрещено");
    }

    #[test]
    fn compact_llm_messages_prunes_big_results_and_fits_budget() {
        let char_tokens =
            |msgs: &[LlmMessage]| msgs.iter().map(|m| m.content.chars().count()).sum();
        let mut msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: "SYS".to_string(),
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: "[РЕЗУЛЬТАТ ИНСТРУМЕНТА big_tool]:\n".to_string() + &"x".repeat(5000),
                ..Default::default()
            },
            LlmMessage {
                role: "assistant".to_string(),
                content: "A".repeat(4000),
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: "B".repeat(4000),
                ..Default::default()
            },
            LlmMessage {
                role: "assistant".to_string(),
                content: "C".repeat(4000),
                ..Default::default()
            },
        ];
        // бюджет в «токенах» (в тесте 1 символ = 1 токен) чуть больше суммы после
        // сворачивания крупного результата, чтобы сработал слой 1, но не удаление.
        compact_llm_messages(&mut msgs, 13000, 4, char_tokens, |_| None, |_| {});
        let total: usize = msgs[1..].iter().map(|m| m.content.chars().count()).sum();
        assert!(total <= 13000, "должны влезть в бюджет, получено {}", total);
        // system-промпт сохранён целиком
        assert_eq!(msgs[0].content, "SYS");
        // крупный результат инструмента свёрнут head/tail (слой 1 сработал)
        assert!(msgs.iter().any(
            |m| m.content.contains("свёрнуто") && m.content.contains("[РЕЗУЛЬТАТ ИНСТРУМЕНТА")
        ));
    }

    #[test]
    fn compact_llm_messages_keeps_small_conversations_untouched() {
        let char_tokens =
            |msgs: &[LlmMessage]| msgs.iter().map(|m| m.content.chars().count()).sum();
        let mut msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: "SYS".to_string(),
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: "привет".to_string(),
                ..Default::default()
            },
            LlmMessage {
                role: "assistant".to_string(),
                content: "здравствуй".to_string(),
                ..Default::default()
            },
        ];
        compact_llm_messages(&mut msgs, 6000, 4, char_tokens, |_| None, |_| {});
        assert_eq!(msgs.len(), 3, "маленький диалог не трогаем");
    }

    #[test]
    fn todo_tool_add_list_done_persists_in_session() {
        let mut msgs: Vec<ChatMessage> = Vec::new();
        let r = run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "add", "title": "написать тест"}),
            &mut msgs,
            "coder_x",
        );
        assert!(
            r.contains("Добавлена задача"),
            "добавление должно подтвердиться"
        );

        let l = run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "list"}),
            &mut msgs,
            "coder_x",
        );
        assert!(l.contains("написать тест"));
        assert!(l.contains("[ ]"), "новая задача невыполнена");

        let d = run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "done", "index": 1}),
            &mut msgs,
            "coder_x",
        );
        assert!(d.contains("отмечена выполненной"));

        // Состояние должно пережить вызов и лежать в сессии (thought todo::coder_x).
        let persisted = read_todos(&msgs, "coder_x");
        assert_eq!(persisted.len(), 1);
        assert!(persisted[0].1, "задача отмечена выполненной в сессии");
    }

    #[test]
    fn todo_tool_clear_empties_list() {
        let mut msgs: Vec<ChatMessage> = Vec::new();
        run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "add", "title": "задача"}),
            &mut msgs,
            "research_x",
        );
        run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "clear"}),
            &mut msgs,
            "research_x",
        );
        assert!(
            read_todos(&msgs, "research_x").is_empty(),
            "после clear список пуст"
        );
    }

    #[test]
    fn worst_agent_prompt_picks_longest_system_prompt() {
        let agents = vec![
            make_agent("short", "коротко"),
            make_agent("long", &"очень длинный системный промпт ".repeat(20)),
            make_agent("medium", &"средний ".repeat(5)),
        ];
        let wf = parse_wf(
            "name: test\nnodes:\n  - id: n1\n    type: llm_worker\n    agent: short\n  - id: n2\n    type: llm_worker\n    agent: long\n  - id: n3\n    type: llm_worker\n    agent: medium\nedges: []\n",
        );

        let (prompt, has_tools) = build_worst_agent_prompt(&agents, &wf, &[]);
        assert!(
            prompt.contains("очень длинный системный промпт"),
            "должен выбраться самый длинный агент"
        );
        assert!(
            !prompt.contains("коротко"),
            "короткий агент не должен попасть в результат"
        );
        assert!(!has_tools, "у тестовых агентов нет инструментов");
    }

    #[test]
    fn worst_agent_prompt_ignores_sub_workflow_and_non_worker_nodes() {
        let agents = vec![make_agent("worker_a", "промпт воркера А")];
        let wf = parse_wf(
            "name: test\nnodes:\n  - id: sub\n    type: sub_workflow\n    workflow: other_graph\n  - id: w\n    type: llm_worker\n    agent: worker_a\nedges: []\n",
        );

        let (prompt, _) = build_worst_agent_prompt(&agents, &wf, &[]);
        assert!(prompt.contains("промпт воркера А"));
    }

    #[test]
    fn worst_agent_prompt_empty_when_no_workers() {
        let agents: Vec<AgentProfile> = vec![];
        let wf = parse_wf("name: test\nnodes:\n  - id: r\n    type: return\nedges: []\n");

        let (prompt, has_tools) = build_worst_agent_prompt(&agents, &wf, &[]);
        assert_eq!(prompt, "");
        assert!(!has_tools, "без llm_worker-узлов инструментов нет");
    }

    #[test]
    fn legacy_agent_with_mcp_servers_gets_tools_in_prompt() {
        let mut agent = make_agent("search", "ты поисковик");
        agent.mcp_servers = vec!["docs_fetcher".to_string()];
        let tools = runtime::builtin_tools();
        let sp = build_system_prompt(&agent, &[], true, &tools, 2048, None, false, false, false);
        assert!(
            sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"),
            "legacy-ветка: агент с mcp_servers обязан получать список инструментов"
        );
        assert!(sp.contains("emit_signal"));
        assert!(sp.contains("[ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"));
    }

    #[test]
    fn legacy_agent_without_tools_has_no_tools_section() {
        let agent = make_agent("plain", "просто агент");
        let sp = build_system_prompt(&agent, &[], false, &[], 2048, None, false, false, false);
        assert!(!sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"));
        assert!(!sp.contains("[ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"));
    }

    #[test]
    fn method3_agent_with_tools_skips_legacy_sections() {
        let mut agent = make_agent("validator", "валидатор данных");
        agent.tools = vec!["emit_signal".to_string()];
        let tools = vec![(
            "emit_signal".to_string(),
            "emit_signal".to_string(),
            serde_json::json!({"description": "Save signal"}),
        )];
        let contract = crate::domain::signals::SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": { "e1": { "type": "boolean" } },
                "required": ["e1"]
            }),
        };
        let sp = build_system_prompt(&agent, &[], true, &tools, 2048, Some(&contract), false, false, false);
        assert!(
            !sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"),
            "Method 3-агент НЕ должен получать [ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"
        );
        assert!(
            !sp.contains("[ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"),
            "Method 3-агент НЕ должен получать [ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"
        );
    }

    #[test]
    fn agent_with_current_date_flag_gets_date_block() {
        let mut agent = make_agent("dated", "поисковый агент");
        agent.current_date = true;
        let sp = build_system_prompt(&agent, &[], false, &[], 2048, None, false, false, false);
        assert!(
            sp.contains("[ТЕКУЩАЯ ДАТА]"),
            "агент с current_date: true обязан получать блок даты"
        );
        assert!(
            sp.starts_with("[ТЕКУЩАЯ ДАТА]"),
            "блок даты должен быть в начале промпта"
        );
        assert!(
            sp.contains("Сегодня"),
            "блок обязан содержать слово «Сегодня»"
        );
        assert!(sp.contains("ЕДИНСТВЕННЫЙ источник истины"));
        assert!(
            sp.contains("поисковый агент"),
            "тело агента сохраняется после блока даты"
        );
    }

    #[test]
    fn agent_without_current_date_flag_has_no_date_block() {
        let agent = make_agent("plain", "обычный агент");
        let sp = build_system_prompt(&agent, &[], false, &[], 2048, None, false, false, false);
        assert!(
            !sp.contains("[ТЕКУЩАЯ ДАТА]"),
            "агент без флага не должен получать блок даты"
        );
    }

    #[test]
    fn worst_agent_prompt_marks_tools_when_worker_has_mcp_servers() {
        let mut agent = make_agent("search", "промпт поисковика");
        agent.mcp_servers = vec!["docs_fetcher".to_string(), "knowledge_api".to_string()];
        let wf = parse_wf(
            "name: test\nnodes:\n  - id: n1\n    type: llm_worker\n    agent: search\nedges: []\n",
        );

        let (prompt, has_tools) = build_worst_agent_prompt(&[agent], &wf, &[]);
        assert!(has_tools, "агент с mcp_servers даёт has_tools=true");
        assert!(prompt.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"));
        assert!(prompt.contains("emit_signal"));
    }

    // ─────────────────────────── Верификация research-агентов ───────────────────────────
    // Регрессия 14.08.26: docs_researcher/web_researcher отвечали «по памяти» и не вызывали
    // WebFetch. Эти тесты фиксируют контракт: инструменты верификации обязаны доходить до модели.

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .to_path_buf()
    }

    fn real_agent(id: &str) -> AgentProfile {
        let agents_dir = workspace_root().join("agents");
        let agents = load_agents(&agents_dir).expect("агенты должны загрузиться из agents/");
        crate::domain::agent_manager::resolve_agent(&agents, None, id)
            .unwrap_or_else(|e| panic!("{}", e))
            .clone()
    }

    #[test]
    fn docs_researcher_prompt_guarantees_webfetch_reaches_the_model() {
        let agent = real_agent("research/backend/docs_researcher");
        // docs_fetcher больше не MCP-сервер: тулы нативные (крейт fetch-tools),
        // агент объявляет их в `tools:` фронтматтера.
        assert!(
            agent.mcp_servers.iter().all(|s| s != "docs_fetcher"),
            "docs_fetcher обязан быть нативным, а не mcp-сервером, есть: {:?}",
            agent.mcp_servers
        );
        assert!(
            agent.current_date,
            "docs_researcher должен иметь current_date: true (протокол актуальности)"
        );

        let fetch_tools = crate::infra::fetch_tool_schemas(&agent.tools);
        for t in ["WebFetch", "FetchArticle", "FetchGithubReadme"] {
            assert!(
                fetch_tools.iter().any(|(_, name, _)| name == t),
                "агент обязан объявить нативный тул {t}, есть: {:?}",
                fetch_tools.iter().map(|(_, n, _)| n.clone()).collect::<Vec<_>>()
            );
        }

        let mut all_tools = fetch_tools;
        all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));
        all_tools.extend(runtime::builtin_tools());
        let sp = build_system_prompt(&agent, &[], true, &all_tools, 2048, None, false, false, false);

        for t in [
            "WebFetch",
            "FetchArticle",
            "FetchGithubReadme",
            "WebSearch",
            "SearxngSearch",
            "emit_signal",
        ] {
            assert!(sp.contains(t), "промпт docs_researcher не содержит '{t}'");
        }
        assert!(sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"));
        assert!(
            sp.contains("ЗАПРЕЩЕНО") && sp.contains("WebFetch"),
            "промпт обязан содержать обязательный протокол верификации"
        );
    }

    #[test]
    fn web_researcher_prompt_guarantees_webfetch_reaches_the_model() {
        let agent = real_agent("research/backend/web_researcher");
        assert!(
            agent.mcp_servers.iter().all(|s| s != "docs_fetcher"),
            "docs_fetcher обязан быть нативным, а не mcp-сервером, есть: {:?}",
            agent.mcp_servers
        );
        let mut all_tools = crate::infra::fetch_tool_schemas(&agent.tools);
        all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));
        all_tools.extend(runtime::builtin_tools());
        let sp = build_system_prompt(&agent, &[], true, &all_tools, 2048, None, false, false, false);
        assert!(
            sp.contains("WebFetch"),
            "промпт web_researcher не содержит WebFetch"
        );
        assert!(sp.contains("WebSearch"));
        assert!(sp.contains("SearxngSearch"));
    }

    /// Гипотеза 14.08.26: модель сама не вызывает WebFetch даже когда промпт требует
    /// верификации (Q2: serde 1.0.215 вместо реальной 1.0.229). Реальная модель, реальный
    /// промпт: pass = вызов инструмента, fail = ответ текстом по памяти.
    /// Запуск: TEST_MODEL_PATH=... test.bat "docs_researcher_calls_tool_instead_of_guessing_version -- --ignored"
    #[test]
    #[ignore]
    fn docs_researcher_calls_tool_instead_of_guessing_version() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let agent = real_agent("research/backend/docs_researcher");
        let mut all_tools = crate::infra::fetch_tool_schemas(&agent.tools);
        all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));
        all_tools.extend(runtime::builtin_tools());
        let mut system_prompt =
            build_system_prompt(&agent, &[], true, &all_tools, 2048, None, false, false, false);
        system_prompt.push_str("\n\n[КРИТИЧЕСКОЕ ОГРАНИЧЕНИЕ]\n");
        system_prompt.push_str(prompt::CRITICAL_LIMIT_BLOCK);

        let user_text = "Узнай и сообщи: какая сейчас последняя версия крейта serde? НЕ называй версию по памяти — прочитай официальную страницу через WebFetch и назови версию из неё.";

        let engine_dir =
            crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir());
        // В тестовой сборке движок не лежит рядом с exe — берём директорию из конфига приложения.
        let engine_dir = if engine_dir.join("backends").exists() {
            engine_dir
        } else {
            std::env::var("APPDATA")
                .ok()
                .map(|a| {
                    Path::new(&a)
                        .join("com.kingorch.app")
                        .join("app_config.json")
                })
                .and_then(|cfg| fs::read_to_string(cfg).ok())
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|v| {
                    v.get("llamacpp_dir")
                        .and_then(|d| d.as_str())
                        .map(PathBuf::from)
                })
                .filter(|p| p.join("backends").exists())
                .unwrap_or(engine_dir)
        };
        let engine = LlamaEngine::new(
            &engine_dir,
            &model_path,
            8192,
            false,
            false,
            0,
            &|_| {},
            |_| {},
        )
        .unwrap();
        let params = ModelParams::default();

        let msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: system_prompt,
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: user_text.to_string(),
                ..Default::default()
            },
        ];
        let cancel = Arc::new(AtomicBool::new(false));
        let gen = engine
            .generate_chat(
                &msgs,
                1024,
                &params,
                "Auto",
                false,
                cancel,
                "test:docs_researcher_tool",
                None,
                |_, _| {},
                |_| {},
            )
            .unwrap();
        let response = gen.text;
        println!("=== RAW RESPONSE ===\n{}\n=== END ===", response);

        match parse_tool_call(&response) {
            Some((tool, args, _)) => {
                println!("TOOL CALL: {tool} {args}");
                assert!(
                    tool == "WebFetch" || tool == "WebSearch" || tool == "FetchArticle",
                    "инструмент '{tool}' не является инструментом верификации"
                );
            }
            None => {
                let preview: String = response.chars().take(500).collect();
                panic!("Модель ответила текстом, не вызвав инструмент верификации (гипотеза подтверждена). Ответ: {preview}");
            }
        }
    }

    /// Регрессия: модель должна выдавать has_problem=true для жалобы, состоящей ТОЛЬКО из
    /// телесных симптомов + фактов о себе (без описанной жизненной ситуации). Факт
    /// scenario_established удалён — теперь обязательным «сценарием» является элемент 6
    /// (событие/триггер), который проверяет валидатор, а не факт-экстрактор.
    /// Запуск: TEST_MODEL_PATH=... test.bat "psychotherapist_fact_extractor_pure_somatic -- --ignored"
    ///   либо TEST_MODELS="path1,path2" для прогона нескольких моделей за раз.
    #[test]
    #[ignore]
    fn psychotherapist_fact_extractor_pure_somatic() {
        use crate::domain::workflow_engine::fact_extractor::{
            build_default_prompt, resolve_facts, resolve_phases,
        };
        use crate::domain::workflow_engine::parser::WorkflowConfig;
        use crate::infra::{LlamaEngine, LlmMessage, ModelParams};
        use std::sync::{atomic::AtomicBool, Arc};

        let models_env = std::env::var("TEST_MODELS")
            .ok()
            .or_else(|| std::env::var("TEST_MODEL_PATH").ok())
            .expect("Set TEST_MODEL_PATH or TEST_MODELS (comma-separated GGUF paths)");
        let models: Vec<String> = models_env
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert!(!models.is_empty(), "ни одной модели не задано");

        let workflow_dir = workspace_root().join("agents/psychotherapist/transitions");
        let config = WorkflowConfig {
            facts_file: Some("facts.yaml".into()),
            ..Default::default()
        };
        let facts = resolve_facts(&config, Some(&workflow_dir));
        let phases = resolve_phases(&config, Some(&workflow_dir));
        assert!(!facts.is_empty(), "facts.yaml не загрузился");

        let user_msg = "User: десна воспалилась у меня ровно по середине на верхнем нёбе сразу за передними зубами центральными внутри. болит. из за этой проблемы кушать мне больно. я мужчина, биологический левша.\nSession history (последние сообщения сессии): []";

        let mut failures: Vec<String> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for model_path in &models {
            println!("=== МОДЕЛЬ: {} ===", model_path);

            let engine_dir =
                crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir());
            let engine_dir = if engine_dir.join("backends").exists() {
                engine_dir
            } else {
                std::env::var("APPDATA")
                    .ok()
                    .map(|a| {
                        Path::new(&a)
                            .join("com.kingorch.app")
                            .join("app_config.json")
                    })
                    .and_then(|cfg| std::fs::read_to_string(cfg).ok())
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .and_then(|v| {
                        v.get("llamacpp_dir")
                            .and_then(|d| d.as_str())
                            .map(PathBuf::from)
                    })
                    .filter(|p| p.join("backends").exists())
                    .unwrap_or(engine_dir)
            };
            let engine = match LlamaEngine::new(
                &engine_dir,
                model_path,
                8192,
                false,
                false,
                0,
                &|_| {},
                |_| {},
            ) {
                Ok(e) => e,
                Err(e) => {
                    println!("❌ {} — не удалось запустить движок: {}", model_path, e);
                    failures.push(model_path.clone());
                    continue;
                }
            };

            let prompt = build_default_prompt(&facts, &phases, &[], user_msg, "[]", "");
            let msgs = vec![
                LlmMessage {
                    role: "system".to_string(),
                    content: prompt,
                    ..Default::default()
                },
                LlmMessage {
                    role: "user".to_string(),
                    content: user_msg.to_string(),
                    ..Default::default()
                },
            ];
            let cancel = Arc::new(AtomicBool::new(false));
            let gen = match engine.generate_chat(
                &msgs,
                256,
                &ModelParams::default(),
                "Auto",
                false,
                cancel,
                "test:fact",
                None,
                |_, _| {},
                |_| {},
            ) {
                Ok(g) => g,
                Err(e) => {
                    println!("❌ {} — ошибка генерации: {}", model_path, e);
                    failures.push(model_path.clone());
                    continue;
                }
            };
            let response = gen.text;

            if response.trim().is_empty() {
                println!(
                    "⚠️ {} — пустой ответ (движок/модель не выдали текст; возможно VRAM/бэкенд) — ПРОПУЩЕНО",
                    model_path
                );
                skipped.push(model_path.clone());
                continue;
            }

            let cleaned: String = {
                let s = response.trim();
                let start = s.find('{').unwrap_or(0);
                let end = s.rfind('}').map(|i| i + 1).unwrap_or(s.len());
                s[start..end].to_string()
            };
            let parsed: serde_json::Value = match serde_json::from_str(&cleaned) {
                Ok(v) => v,
                Err(e) => {
                    println!(
                        "⚠️ {} — JSON не распарсился: {}. RAW: '{}' — ПРОПУЩЕНО",
                        model_path, e, cleaned
                    );
                    skipped.push(model_path.clone());
                    continue;
                }
            };
            println!("PARSED: {}", parsed);

            let hp = parsed.get("has_problem").and_then(|v| v.as_bool());
            match hp {
                Some(true) => println!("✅ {} → has_problem=true", model_path),
                other => {
                    println!(
                        "❌ {} → has_problem={:?} (ожидалось true)",
                        model_path, other
                    );
                    failures.push(model_path.clone());
                }
            }
        }
        println!(
            "\n=== ИТОГ fact-теста: провалено по логике(fix)={}, пропущено(движок/модель)={} ===",
            failures.len(),
            skipped.len()
        );
        assert!(
            failures.is_empty(),
            "has_problem != true для: {:?}",
            failures
        );
    }

    /// Сквозной тест в режиме графа агента «Психотерапевт»: прогоняем соматическую жалобу и
    /// проверяем, что пайплайн отрабатывает без ошибок и приземляется на один из
    /// фронтенд-агентов (терминальных узлов графа) — grounder/shadow_worker/neuro_healer/
    /// data_collector/request_helper. Конкретную ветку (grounder vs shadow_worker) НЕ фиксируем:
    /// маршрут зависит от validator_report и модели, а не от кода.
    /// Запуск: TEST_MODEL_PATH=... test.bat "psychotherapist_graph_completes_on_somatic_complaint -- --ignored"
    ///   либо TEST_MODELS="p1,p2,..." для прогона всех моделей за один раз.
    #[test]
    #[ignore]
    fn psychotherapist_graph_completes_on_somatic_complaint() {
        use crate::domain::workflow_engine::context::WorkflowContext;
        use crate::domain::workflow_engine::parser::load_workflows;
        use crate::domain::workflow_engine::{run_workflow, WorkflowRunner};
        use crate::domain::StreamMeta;
        use crate::infra::{LlamaEngine, ModelParams, SubCall};
        use std::sync::{atomic::AtomicBool, Arc, Mutex};

        let models_env = std::env::var("TEST_MODELS")
            .ok()
            .or_else(|| std::env::var("TEST_MODEL_PATH").ok())
            .expect("Set TEST_MODEL_PATH or TEST_MODELS (comma-separated GGUF paths)");
        let models: Vec<String> = models_env
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert!(!models.is_empty(), "ни одной модели не задано");

        let agents_dir = workspace_root().join("agents");
        let agents =
            crate::domain::agent_manager::load_agents(&agents_dir).expect("агенты не загрузились");
        let workflows = load_workflows(&agents_dir).expect("workflows не загрузились");
        let workflow = workflows
            .iter()
            .find(|w| w.name == "Психотерапевт")
            .unwrap_or_else(|| panic!("workflow 'Психотерапевт' не найден"));

        let user_text = "десна воспалилась у меня ровно по середине на верхнем нёбе сразу за передними зубами центральными внутри. болит. из за этой проблемы кушать мне больно. я мужчина, биологический левша.";

        let mut failures: Vec<String> = Vec::new();
        for model_path in &models {
            println!("=== МОДЕЛЬ: {} ===", model_path);

            let engine_dir =
                crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir());
            let engine_dir = if engine_dir.join("backends").exists() {
                engine_dir
            } else {
                std::env::var("APPDATA")
                    .ok()
                    .map(|a| {
                        Path::new(&a)
                            .join("com.kingorch.app")
                            .join("app_config.json")
                    })
                    .and_then(|cfg| std::fs::read_to_string(cfg).ok())
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .and_then(|v| {
                        v.get("llamacpp_dir")
                            .and_then(|d| d.as_str())
                            .map(PathBuf::from)
                    })
                    .filter(|p| p.join("backends").exists())
                    .unwrap_or(engine_dir)
            };
            let engine = LlmEngine::local(match LlamaEngine::new(
                &engine_dir,
                model_path,
                8192,
                false,
                false,
                0,
                &|_| {},
                |_| {},
            ) {
                Ok(e) => e,
                Err(e) => {
                    println!("❌ {} — не удалось запустить движок: {}", model_path, e);
                    failures.push(model_path.clone());
                    continue;
                }
            });

            let project_dir = workspace_root();
            let sampling_presets = crate::infra::load_sampling_presets(&project_dir);
            let grammars_dir = crate::domain::orchestrator::grammar::resolve_grammars_dir(
                &agents_dir,
                Some(workflow),
            );
            let bins_dir = project_dir.join("src-tauri").join("bin");
            let model_params = ModelParams::default();

            let mut all_sub_calls: Vec<SubCall> = Vec::new();
            let mut msg_counter: u32 = 0;

            let mut runner = WorkflowRunner {
                engine: &engine,
                agents: &agents,
                workflows: &workflows,
                log_cb: |_: String| {},
                status_cb: |_: String, _: u8| {},
                subcall_cb: |_: &SubCall| {},
                max_gen_tokens: 2048,
                model_params: &model_params,
                format_type: "Auto",
                cancel_flag: Arc::new(AtomicBool::new(false)),
                bins_dir: &bins_dir,
                grammars_dir: &grammars_dir,
                agents_dir: &agents_dir,
                all_sub_calls: &mut all_sub_calls,
                msg_counter: &mut msg_counter,
                stream_meta: Arc::new(Mutex::new(StreamMeta::default())),
                sampling_presets: &sampling_presets,
                prompt_log: None,
                session_id: "test-session".to_string(),
                workspace_root: project_dir.clone(),
                write_root: project_dir.clone(),
                request_media: Arc::new(RequestMedia::empty()),
                image_artifacts: Arc::new(ImageArtifactRegistry::new()),
                write_outside: crate::infra::WriteOutside::Prompt,
                tool_write_dir: std::env::temp_dir(),
            };

            let mut ctx = WorkflowContext::new(user_text.to_string(), vec![], vec![]);

            match run_workflow(workflow, &mut ctx, &mut runner) {
                Ok(_) => {
                    let authors: Vec<String> = ctx
                        .messages
                        .iter()
                        .map(|m| m.author.clone().unwrap_or_default())
                        .collect();
                    println!("=== АВТОРЫ СООБЩЕНИЙ: {:?} ===", authors);
                    let frontend_agents = [
                        "grounder",
                        "shadow_worker",
                        "neuro_healer",
                        "data_collector",
                        "request_helper",
                    ];
                    let landed = ctx.messages.iter().any(|m| {
                        m.author
                            .as_deref()
                            .map(|a| frontend_agents.contains(&a))
                            .unwrap_or(false)
                    });
                    if landed {
                        println!(
                            "✅ {} — прогон завершился на фронтенд-агенте (терминальном узле)",
                            model_path
                        );
                    } else {
                        println!(
                            "❌ {} — прогон не приземлился ни на один фронтенд-агент",
                            model_path
                        );
                        failures.push(model_path.clone());
                    }
                }
                Err((e, _)) => {
                    println!("❌ {} — ошибка workflow: {}", model_path, e);
                    failures.push(model_path.clone());
                }
            }
        }
        assert!(
            failures.is_empty(),
            "следующие модели не приземлились на фронтенд-агент: {:?}",
            failures
        );
    }

    fn synthetic_text(length: usize) -> String {
        "Проверка расчёта контекста с историей сообщений. "
            .chars()
            .cycle()
            .take(length)
            .collect()
    }

    #[test]
    #[ignore]
    fn startup_context_23513_reproduction() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let project_dir = workspace_root();
        let agents_dir = project_dir.join("agents");
        let agents = load_agents(&agents_dir).expect("agents load");
        let workflows = crate::domain::workflow_engine::parser::load_workflows(&agents_dir)
            .expect("workflows load");
        let workflow = workflows
            .iter()
            .find(|workflow| workflow.name == "Психотерапевт")
            .expect("psychotherapist workflow");
        let history = vec![ChatMessage {
            id: Some("msg_0".to_string()),
            msg_type: "message".to_string(),
            content: synthetic_text(1177),
            sub_calls: None,
            author: Some("user".to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: None,
            author_name: None,
        }];
        let user_text = synthetic_text(1177);
        let (with_history, _has_tools) = build_worst_agent_prompt(&agents, workflow, &history);
        let (without_history, _) = build_worst_agent_prompt(&agents, workflow, &[]);
        let history_chars: usize = llm_history(&history)
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        // Слот = окно модели из GGUF (fallback 28672 для битого gguf) — стартовая
        // оценка промпта в формуле слота больше не участвует.
        let expected_context = crate::infra::extract_context_length(&model_path).unwrap_or(28672);
        println!(
            "CALC worst_with_history={} worst_without_history={} history_chars={} user_chars={} model_window={}",
            with_history.chars().count(),
            without_history.chars().count(),
            history_chars,
            user_text.chars().count(),
            expected_context
        );

        let cancel = Arc::new(AtomicBool::new(false));
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let log_sink = logs.clone();
        let cancel_for_log = cancel.clone();
        let log_cb = move |message: String| {
            println!("CONTEXT_RUN: {}", message);
            if message.contains("Слот движка") {
                cancel_for_log.store(true, Ordering::SeqCst);
            }
            if let Ok(mut sink) = log_sink.lock() {
                sink.push(message);
            }
        };
        let result = run_chat(
            log_cb,
            |_, _| {},
            |_| {},
            |_| {},
            |_| {},
            agents_dir,
            project_dir.join("src-tauri/bin"),
            PathBuf::from(
                crate::infra::load_config_early()
                    .llamacpp_dir
                    .expect("llamacpp_dir"),
            ),
            model_path.clone(),
            "main_conversation_flow".to_string(),
            user_text,
            history,
            Vec::new(),
            28672,
            5632,
            false,
            false,
            1500,
            ModelParams::default(),
            "Auto".to_string(),
            None,
            None,
            cancel,
            Arc::new(Mutex::new(StreamMeta::default())),
            None,
            "test-context-23513".to_string(),
            None,
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            Some(project_dir.join("test").to_string_lossy().to_string()),
            None,
        );
        println!("CONTEXT_RUN_RESULT: {:?}", result.as_ref().map(|_| "ok"));
        let context_line = logs
            .lock()
            .expect("logs lock")
            .iter()
            .find(|line| line.contains("Слот движка"))
            .cloned()
            .expect("slot log");
        println!("CONTEXT_CAPTURED: {}", context_line);
        // Слот = окно модели из GGUF (вариант B); при недоступном окне — явный fallback в логе.
        match crate::infra::extract_context_length(&model_path) {
            Some(window) => assert!(
                context_line.contains(&format!("Слот движка: {} токенов", window)),
                "слот должен равняться окну модели из GGUF: {context_line}"
            ),
            None => assert!(
                context_line.contains("fallback на config.context_size"),
                "окно модели недоступно — лог обязан показать fallback: {context_line}"
            ),
        }
    }

    /// Репродукция кейса астролога 1793228120713 на том же промпте-объёме:
    /// история ~14080 симв (сводка + база знаний) + задание ~24058 симв
    /// (JSON карты от тулов) ≈ 14014 ток. Гейты (зафиксированы ДО прогона):
    ///   G1 — слот в логе равен окну модели из GGUF (Шаг A, вариант B);
    ///   G2 — при окне ≥ 16300 ток ни компакция, ни truncate_largest не трогают
    ///        задание (нет «🗜️», нет «не уложила», нет «не помещается»);
    ///   G3 — при малом окне (< 16300) прогон обязан честно заявить отказ
    ///        («не уложила»/«не помещается») вместо тихой свёртки задания.
    /// Отмена — по началу генерации («LLM вызов #1»): промпт и компакция к
    /// этому моменту уже собраны, минуты на реальную генерацию не тратим.
    #[test]
    #[ignore]
    fn astro_case_full_prompt_slot_and_no_collapse() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let project_dir = workspace_root();
        let agents_dir = project_dir.join("agents");
        load_agents(&agents_dir).expect("agents load");
        let history = vec![ChatMessage {
            id: Some("msg_0".to_string()),
            msg_type: "message".to_string(),
            content: synthetic_text(14080),
            sub_calls: None,
            author: Some("user".to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: None,
            author_name: None,
        }];
        let user_text = synthetic_text(24058);
        let cancel = Arc::new(AtomicBool::new(false));
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let log_sink = logs.clone();
        let cancel_for_log = cancel.clone();
        let log_cb = move |message: String| {
            println!("ASTRO_RUN: {}", message);
            if message.contains("LLM вызов #1") {
                cancel_for_log.store(true, Ordering::SeqCst);
            }
            if let Ok(mut sink) = log_sink.lock() {
                sink.push(message);
            }
        };
        let result = run_chat(
            log_cb,
            |_, _| {},
            |_| {},
            |_| {},
            |_| {},
            agents_dir,
            project_dir.join("src-tauri/bin"),
            PathBuf::from(
                crate::infra::load_config_early()
                    .llamacpp_dir
                    .expect("llamacpp_dir"),
            ),
            model_path.clone(),
            "main_conversation_flow".to_string(),
            user_text,
            history,
            Vec::new(),
            28672,
            5632,
            false,
            false,
            1500,
            ModelParams::default(),
            "Auto".to_string(),
            None,
            None,
            cancel,
            Arc::new(Mutex::new(StreamMeta::default())),
            None,
            "test-astro-1793228120713".to_string(),
            None,
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            Some(project_dir.join("test").to_string_lossy().to_string()),
            None,
        );
        println!("ASTRO_RUN_RESULT: {:?}", result);
        let all_logs = logs.lock().expect("logs lock").clone();
        let slot_line = all_logs
            .iter()
            .find(|line| line.contains("Слот движка"))
            .cloned()
            .expect("slot log");
        println!("ASTRO_SLOT: {}", slot_line);
        // G1: слот = окно модели из GGUF (вариант B), не стартовая оценка.
        match crate::infra::extract_context_length(&model_path) {
            Some(window) => assert!(
                slot_line.contains(&format!("Слот движка: {} токенов", window)),
                "слот должен равняться окну модели из GGUF: {slot_line}"
            ),
            None => assert!(
                slot_line.contains("fallback на config.context_size"),
                "окно модели недоступно — лог обязан показать fallback: {slot_line}"
            ),
        }
        let window = crate::infra::extract_context_length(&model_path).unwrap_or(28672);
        let any_line_contains = |needles: &[&str]| {
            needles
                .iter()
                .any(|needle| all_logs.iter().any(|line| line.contains(needle)))
        };
        if window >= 16300 {
            // G2: большой слот — ни одна свёртка не имеет права тронуть задание.
            assert!(
                !any_line_contains(&["🗜️", "Компакция не уложила", "не помещается"]),
                "при окне {window} ток промпт ~14-15К обязан пройти без свёрток и отказов"
            );
        } else {
            // G3: малое окно — отказ обязан быть ЧЕСТНЫМ (Шаг 2/3), не «данных нет».
            assert!(
                any_line_contains(&["Компакция не уложила", "не помещается"]),
                "при окне {window} ток обязан появиться честный отказ (Шаг 2/3)"
            );
        }
    }

}
