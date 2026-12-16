//! `run_chat` — точка входа хода: подготовка движка/контекста и запуск
//! workflow или legacy-агента.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;
use super::run_chat_prep::*;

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

    let (uses_image_selection, any_vision_agent) =
        detect_image_usage(workflow_match, &agents, &agent_id);
    let image_catalog_text = if uses_image_selection {
        request_media.candidate_prompt()
    } else {
        String::new()
    };
    let engine_ctx_limit = compute_engine_slot(
        workflow_match,
        &agents,
        &agent_id,
        &history,
        &user_text,
        max_gen_tokens,
        &model_path,
        context_size,
        &log_cb,
    );

    // ── Резолв mmproj по потребности графа (PRP 04.11.26, Шаг 3) ──
    let mmproj_path = resolve_mmproj_for_chat(
        mmproj_path,
        any_vision_agent,
        !image_catalog_text.is_empty(),
        cloud_endpoint.is_some(),
        mmproj_resolver.as_deref(),
        &model_path,
        &log_cb,
    );

    let engine = create_chat_engine(
        cloud_endpoint,
        model_path,
        any_vision_agent,
        mmproj_path,
        &engine_dir,
        engine_ctx_limit,
        kv_quant_keys,
        kv_quant_values,
        reasoning_budget,
        &log_cb,
        stream_cb,
        reasoning_cb,
        cloud_requests,
    )?;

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
        let mut ctx = build_workflow_context(
            actual_user_text.clone(),
            &messages_store,
            &recent_history,
            &request_media,
        );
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
                fallback_error = handle_workflow_error(
                    &mut ctx,
                    e,
                    partial_msgs,
                    &cancel_flag,
                    &engine,
                    &log_cb,
                );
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
        return run_legacy_branch(
            primary_agent,
            &agents,
            &engine,
            user_text,
            &history,
            recent_history,
            request_media,
            image_artifacts,
            max_gen_usize,
            &model_params,
            &format_type,
            cancel_flag,
            &mut all_sub_calls,
            &bins_dir,
            &grammars_dir,
            &mut messages_store,
            &mut msg_counter,
            stream_meta,
            prompt_log,
            &session_id,
            &tools_root,
            &write_root,
            write_outside,
            &log_cb,
            status_cb,
            subcall_cb,
        );
    }
    // Движок создан, но entry point не найден — дропается на выходе
    // (гасит свой llama-server).
    Err(format!(
        "Entry point '{}' не найден: нет ни workflow, ни .md агента с таким ID",
        agent_id
    ))
}

/// Legacy-режим: `agent_id` пришёл из UI/API — ссылка ГЛОБАЛЬНАЯ (полный путь
/// от корня `agents/` либо плоский агент корня). Строгий резолв без фоллбэка
/// по имени файла: призрак из архива не может «победить» актуального агента.
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_legacy_branch<L, S, C>(
    primary_agent: &AgentProfile,
    agents: &[AgentProfile],
    engine: &LlmEngine,
    user_text: String,
    history: &[ChatMessage],
    recent_history: Vec<ChatMessage>,
    request_media: Arc<RequestMedia>,
    image_artifacts: Arc<ImageArtifactRegistry>,
    max_gen_usize: usize,
    model_params: &ModelParams,
    format_type: &str,
    cancel_flag: Arc<AtomicBool>,
    all_sub_calls: &mut Vec<SubCall>,
    bins_dir: &Path,
    grammars_dir: &Path,
    messages_store: &mut Vec<ChatMessage>,
    msg_counter: &mut u32,
    stream_meta: Arc<Mutex<StreamMeta>>,
    prompt_log: Option<std::path::PathBuf>,
    session_id: &str,
    tools_root: &Path,
    write_root: &Path,
    write_outside: crate::infra::WriteOutside,
    log_cb: &L,
    status_cb: S,
    subcall_cb: C,
) -> Result<ChatRunResult, String>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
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
    let final_res = super::run_agent_node(
        log_cb.clone(),
        status_cb,
        subcall_cb,
        engine,
        primary_agent,
        agents,
        user_text,
        recent_history,
        request_media.clone(),
        image_artifacts.clone(),
        max_gen_usize,
        model_params,
        format_type,
        cancel_flag,
        0,
        all_sub_calls,
        None,
        bins_dir,
        grammars_dir,
        messages_store,
        msg_counter,
        String::new(),
        None,
        stream_meta.clone(),
        true,
        prompt_log.clone(),
        session_id.to_string(),
        tools_root.to_path_buf(),
        write_root.to_path_buf(),
        write_outside,
        &mut pending_signal,
    )?;

    // Fail-fast: если primary-агент вернул ошибку — не сохраняем её как ответ
    if super::is_agent_error(&final_res) {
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
    attach_legacy_artifacts(&mut final_message, &image_artifacts, log_cb)?;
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
        sub_calls: all_sub_calls.clone(),
        messages: messages_store.clone(),
        engine_mode,
        engine_tok_per_sec,
        engine_mode_detail,
        has_error: None,
    })
}
