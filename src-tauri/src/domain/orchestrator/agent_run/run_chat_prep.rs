//! Подготовительные шаги `run_chat`: каталоги, слот движка, mmproj, движок,
//! контекст workflow, ветки исполнения и вложения ответа.
//!
//! Перенесено из `run_chat` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;
use super::*;

/// Определяет, нужен ли каталог изображений в контексте и есть ли в графе
/// vision-агент. Возвращает `(uses_image_selection, any_vision_agent)`.
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
pub(super) fn detect_image_usage(
    workflow_match: Option<&WorkflowDef>,
    agents: &[AgentProfile],
    agent_id: &str,
) -> (bool, bool) {
    let uses_image_selection = if let Some(workflow) = workflow_match {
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
    (uses_image_selection, any_vision_agent)
}

/// Слот движка = ТИР от потребности (PRP 26.11.20, Вариант B): need_ctx от
/// истории + задания + МАКСИМУМА системных промптов графа (спец
/// 21.11.2026, 07-ответ.md: без system-терма слот выбирался ниже
/// фактического промпта — валидатор психотерапевта ~20k ток системы при
/// потребности ~4k → HTTP 400 → лишний step-up-респавн на каждом ходу;
/// коэффициент 10/27 ≈ 1/2.7 по факту кириллицы) → next_tier — удвоение от
/// 16384, clamp к окну GGUF (SSOT: extract_context_length). Слот ниже окна
/// безопасен: бюджет компакции считается от ЖЕЛЕЗНОГО потолка
/// (hardware_ctx_limit), а переполнение слота ловит step-up движка
/// (respawn на тир выше) — усечение истории включается только когда данные
/// не влезают в железо в принципе (астро-баг 3dea2ed «данных нет» не
/// воскрешается). Нехватку железа дополнительно режут RAM- и VRAM-гейты
/// движка ДО спавна (их урезание согласовано с бюджетом хоста через
/// hardware_ctx_limit и видно юзеру плашкой vram_notice).
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_engine_slot<L: Fn(String)>(
    workflow_match: Option<&WorkflowDef>,
    agents: &[AgentProfile],
    agent_id: &str,
    history: &[ChatMessage],
    user_text: &str,
    max_gen_tokens: u32,
    model_path: &str,
    context_size: u32,
    log_cb: &L,
) -> u32 {
    let model_window = crate::infra::extract_context_length(model_path);
    let history_chars: usize = history
        .iter()
        .filter(|m| m.msg_type != "thought")
        .map(|m| m.content.chars().count())
        .sum();
    // Максимум системных промптов llm_worker-нод графа: system_prompt агента +
    // фрейм ноды (тот же источник, что и сборка в run_agent_node). Legacy —
    // системный промпт единственного агента. Ошибку резолва фрейма здесь не
    // разворачиваем: битый файл поймает fail-fast ноды при исполнении.
    let max_system_chars: usize = match workflow_match {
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
    engine_ctx_limit
}

/// Резолв mmproj по потребности графа (PRP 04.11.26, Шаг 3).
/// Сигнал «нужен проектор» = vision-агент в графе И картинки в контексте
/// (текущий запрос ИЛИ история: `candidate_prompt()` непуст ⟺ непусты
/// candidates, собранные из вложений запроса и истории). Резолв только по
/// флагу «есть вложения текущего запроса» (api/chat.rs) оставлял дыру —
/// кейс 1793324737511: картинка ехала из истории (origin=история чата),
/// запрос шёл с attachments=[] → ensure-ветка не выполнялась → движок без
/// mmproj → vision-агент слеп. api-фолбэк остаётся: он резолвит до run_chat
/// по текущим вложениям, здесь добиваем исторический случай.
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_mmproj_for_chat<L: Fn(String)>(
    mmproj_path: Option<String>,
    any_vision_agent: bool,
    images_in_context: bool,
    is_cloud: bool,
    mmproj_resolver: Option<&(dyn Fn(&str) -> Option<String> + Send + Sync)>,
    model_path: &str,
    log_cb: &L,
) -> Option<String> {
    let mut mmproj_path = mmproj_path;
    if mmproj_resolve_needed(
        any_vision_agent,
        mmproj_path.is_some(),
        images_in_context,
        is_cloud,
    ) {
        match mmproj_resolver.and_then(|resolve| resolve(&model_path)) {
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
    mmproj_path
}

/// Движок: свежий спавн на каждый ход. Кэш между ходами (C4) откачен
/// 20.11.26 по решению владельца: после хода движок умирает (Drop → плагин
/// гасит llama-server), память освобождается сразу — цена в занятую VRAM
/// после хода не оправдала экономию 3-4.6с/ход (см. замер и
/// tasks/261120_0024-baad336f/201120_2030-Откат C4.md).
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(super) fn create_chat_engine<L, ST, RT>(
    cloud_endpoint: Option<CloudEndpoint>,
    model_path: String,
    any_vision_agent: bool,
    mmproj_path: Option<String>,
    engine_dir: &std::path::Path,
    engine_ctx_limit: u32,
    kv_quant_keys: bool,
    kv_quant_values: bool,
    reasoning_budget: u32,
    log_cb: &L,
    stream_cb: ST,
    reasoning_cb: RT,
    cloud_requests: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> Result<LlmEngine, String>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    ST: Fn(String) + Clone + Send + Sync + 'static,
    RT: Fn(String) + Clone + Send + Sync + 'static,
{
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
    Ok(engine)
}

/// Контекст workflow со всеми каталогами (изображения/видео/лоры/refmod/аудио/
/// таблицы/видео-файлы/GLB/JSON) и `request_media`.
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
pub(super) fn build_workflow_context(
    actual_user_text: String,
    messages_store: &[ChatMessage],
    recent_history: &[ChatMessage],
    request_media: &Arc<RequestMedia>,
) -> WorkflowContext {
    WorkflowContext::new(
        actual_user_text,
        messages_store.to_vec(),
        recent_history.to_vec(),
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
    .with_request_media(request_media.clone())
}

/// Обработка сбоя workflow: долив частичных сообщений, честный текст ошибки
/// (отмена — только при реальном «Стоп»), системное сообщение в чат.
/// Возвращает текст ошибки для `ChatRunResult.has_error`.
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
pub(super) fn handle_workflow_error<L: Fn(String)>(
    ctx: &mut WorkflowContext,
    e: String,
    partial_msgs: Vec<ChatMessage>,
    cancel_flag: &Arc<AtomicBool>,
    engine: &LlmEngine,
    log_cb: &L,
) -> Option<String> {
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
    Some(content)
}

/// Прикрепляет к финальному сообщению legacy-режима артефакты из sub_calls
/// (изображения/видео/Excel/3D/риг/диагностика) и логирует счётчики.
///
/// Перенесено из run_chat (декомпозиция 17.12.2026), поведение не менялось.
pub(super) fn attach_legacy_artifacts<L: Fn(String)>(
    final_message: &mut ChatMessage,
    image_artifacts: &ImageArtifactRegistry,
    log_cb: &L,
) -> Result<(), String> {
    let current_sub_calls = final_message.sub_calls.clone().unwrap_or_default();
    let attached = crate::infra::attach_saved_images_from_sub_calls(
        final_message,
        &current_sub_calls,
        image_artifacts,
    )?;
    let videos_attached = crate::infra::attach_saved_videos_from_sub_calls(
        final_message,
        &current_sub_calls,
        image_artifacts,
    ).map_err(|e| log::error!("[VID-TOOL] Видео не приложены: {}", e)).unwrap_or(0);
    let excel_attached = crate::infra::attach_saved_excel_from_sub_calls(
        final_message,
        &current_sub_calls,
        image_artifacts,
    ).map_err(|e| log::error!("[EXCEL] Файлы не приложены: {}", e)).unwrap_or(0);
    let mesh_attached = crate::infra::attach_saved_meshes_from_sub_calls(
        final_message,
        &current_sub_calls,
        image_artifacts,
    ).map_err(|e| log::error!("[MESH] 3D-модели не приложены: {}", e)).unwrap_or(0);
    let rig_attached = crate::infra::attach_saved_rigged_meshes_from_sub_calls(
        final_message,
        &current_sub_calls,
        image_artifacts,
    ).map_err(|e| log::error!("[RIG] GLB с ригом не приложены: {}", e)).unwrap_or(0);
    let diag_attached = crate::infra::attach_saved_diag_from_sub_calls(
        final_message,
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
    Ok(())
}
