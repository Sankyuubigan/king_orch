//! Сборка промпта и истории LLM для прогона агента: системный промпт с
//! медиа-блоком, llm_messages с фреймом/историей/текущим ходом и компакция.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

/// Системный промпт агента: базовая сборка + медиа-блок + финализация
/// (плагины, инжект отчётов, блок лимита).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_agent_system_prompt(
    agent: &AgentProfile,
    messages: &[ChatMessage],
    has_tools_for_prompt: bool,
    all_tools: &[(String, String, serde_json::Value)],
    max_gen_tokens: usize,
    signal_contract: Option<&SignalContract>,
    is_native: bool,
    is_hybrid: bool,
    is_cloud: bool,
    request_media: &RequestMedia,
    injected_reports: &str,
) -> String {
    let mut system_prompt = build_system_prompt(
        agent,
        messages,
        has_tools_for_prompt,
        all_tools,
        max_gen_tokens,
        signal_contract,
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
    // Локальный сигнальный агент с контрактом: потолок думы задаёт hybrid-GBNF,
    // CRITICAL_LIMIT_BLOCK («3-4 предложения») ему не дописывается.
    let signal_grammar_has_think_limit = signal_contract.is_some() && !is_cloud;
    prompt::finalize_system_prompt(
        &system_prompt,
        &agent.id,
        injected_reports,
        signal_grammar_has_think_limit,
    )
}

/// llm_messages: system → фрейм ноды → история (llm_history) → текущий ход.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn build_llm_messages<L: Fn(String)>(
    agent: &AgentProfile,
    system_prompt: &str,
    agent_frame: Option<&crate::domain::workflow_engine::agent_frame::AgentFrame>,
    messages: &[ChatMessage],
    user_text: &str,
    request_media: &RequestMedia,
    log_cb: &L,
) -> Vec<LlmMessage> {
    let mut llm_messages: Vec<LlmMessage> = vec![LlmMessage {
        role: "system".to_string(),
        content: system_prompt.to_string(),
        ..Default::default()
    }];

    // Фрейм ноды: вставка НА ПОЗИЦИЮ 1, до всей истории (контракт позиции —
    // см. workflow_engine::agent_frame). None → поведение идентично прошлому.
    crate::domain::workflow_engine::agent_frame::apply_frame_to_llm_messages(
        &mut llm_messages,
        agent_frame,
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
    let model_user_text = user_text.to_string();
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

    llm_messages
}

/// Единый pipeline компакции контекста агента (бюджет от железного потолка).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compact_agent_context<L: Fn(String)>(
    engine: &LlmEngine,
    format_type: &str,
    model_params: &ModelParams,
    cancel_flag: &Arc<AtomicBool>,
    log_cb: &L,
    llm_messages: &mut Vec<LlmMessage>,
    max_gen_tokens: usize,
    agent: &AgentProfile,
) {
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
                log_cb,
            )
            .ok()
            .map(|g| g.text.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let compaction = compact_llm_messages(
        llm_messages,
        budget_tokens,
        4,
        token_count,
        summarize,
        log_cb,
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
    let total_after_compaction = token_count(llm_messages);
    if total_after_compaction > budget_tokens {
        log_cb(format!(
            "⚠️ Компакция не уложила контекст агента '{}' в бюджет: ~{} ток при бюджете {} — генерация вернёт честный отказ, данные задания не сворачиваются.",
            agent.id, total_after_compaction, budget_tokens
        ));
    }
}
