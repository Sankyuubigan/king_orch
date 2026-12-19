//! Пролог `run_agent_node`: вложения, signal-контракт, стрим-маркер, набор
//! тулов, native tools, per-agent грамматика и её применение к движку.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

/// Кастомная температура агента из frontmatter поверх переданных `model_params`
/// (только для вызовов НЕ из workflow_engine: оттуда параметры уже приходят с
/// учётом полного каскада приоритетов).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn agent_params_override(
    agent: &AgentProfile,
    model_params: &ModelParams,
    caller_name: Option<&str>,
) -> Option<ModelParams> {
    if caller_name != Some("workflow_engine") && agent.temperature.is_some() {
        let mut p = model_params.clone();
        if let Some(temp) = agent.temperature {
            p.temperature = temp;
        }
        Some(p)
    } else {
        None
    }
}

/// Вложения для LLM-вызова: только у vision-агентов и только картинки
/// (`mime image/*`); прочие вложения зрение не принимает — их тул получает
/// по каталогу ID.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn resolve_agent_attachments<L: Fn(String)>(
    agent: &AgentProfile,
    request_media: &RequestMedia,
    log_cb: &L,
) -> Vec<ChatAttachment> {
    // Зрение — явная способность агента (frontmatter `vision: true`), а не следствие
    // «юзер что-то прикрепил». Без этого LLM-вызов молча уезжал в мультимодальный
    // режим, что роняло llama-server (GGML_ASSERT n_ubatch на не-vision моделях)
    // и переводилось в ложное «переполнение контекста» → бесконечный retry.
    // Инструментам медиа это не мешает: `edit_image` получает файлы напрямую
    // из `request_media` (dispatch.rs), минуя LLM-вызов.
    if agent.vision {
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
    }
}

/// Signal-контракт агента (Method 3) — определяется РАНЬШЕ промпта.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn resolve_signal_contract(
    agent: &AgentProfile,
    grammars_dir: &Path,
) -> Option<SignalContract> {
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
}

/// Маркер стрима: куда выводить токены этого агента (guard восстанавливает
/// предыдущее состояние при выходе).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn begin_agent_stream(
    stream_meta: &Arc<Mutex<StreamMeta>>,
    agent: &AgentProfile,
    allow_stream: bool,
) -> StreamGuard {
    let prev_meta = stream_meta.lock().map(|m| m.clone()).unwrap_or_default();
    {
        let mut m = stream_meta.lock().expect("stream_meta lock poisoned");
        m.kind = if allow_stream { "message" } else { "thought" }.to_string();
        m.author = agent.name.clone();
        m.thinking_done = !allow_stream;
        m.buffer.clear();
    }
    StreamGuard {
        meta: stream_meta.clone(),
        prev: prev_meta,
    }
}

/// Полный набор тулов агента (capability-схемы + builtin + todo) и флаг
/// «есть реальные тулы» (до builtin-расширения).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn assemble_all_tools<L: Fn(String)>(
    agent: &AgentProfile,
    log_cb: &L,
) -> (Vec<(String, String, serde_json::Value)>, bool) {
    let mut all_tools: Vec<(String, String, serde_json::Value)> = Vec::new();
    // MCP выведен из эксплуатации (04.12.2026): спавна нет, только честный лог
    // при непустом `mcp_servers:`. Инструменты объявляются полем `tools:`.
    runtime::load_mcp_servers(log_cb, &agent.mcp_servers);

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

    (all_tools, has_real_tools)
}

/// Нативный OpenAI tools[] (папки coder/research) vs legacy .md.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn build_native_tools<L: Fn(String)>(
    agent: &AgentProfile,
    all_tools: &[(String, String, serde_json::Value)],
    has_real_tools: bool,
    log_cb: &L,
) -> Option<Vec<ToolDefinition>> {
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
        for (_owner, name, schema) in all_tools {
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
    if let Some(defs) = native_tools.as_ref() {
        log_cb(format!("🧩 Агент '{}': нативный tool-calling (OpenAI tools[]), {} инструментов, tool_choice=auto", agent.id, defs.len()));
    }
    native_tools
}

/// Per-agent грамматика и её гибридные производные.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn load_agent_grammar_parts(
    agent: &AgentProfile,
    grammars_dir: &Path,
    signal_contract: Option<&SignalContract>,
    is_native: bool,
) -> (Option<String>, bool, Option<String>) {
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
    (agent_grammar, is_hybrid, hybrid_gbnf)
}

/// Потолок размышления сигнальных агентов (draft-блоки грамматики).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn compute_signal_think_budget(
    agent: &AgentProfile,
    signal_contract: Option<&SignalContract>,
    max_gen_tokens: usize,
    engine: &LlmEngine,
) -> Option<usize> {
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
    signal_contract
        .map(|contract| {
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
        })
        .flatten()
}

/// Эффективный бюджет генерации сигнального агента с bounded-контрактом
/// (слотовый план вердиктов — валидатор и его слои).
///
/// ТЗ спеца 19.12.2026, шаг 1, Вариант А: у слотового контракта конверт — не
/// «остаток» бюджета, а точная величина (`contract_envelope_tokens`: 1221 ток.
/// у валидатора), поэтому при `max_gen_tokens = 2048` и `reasoning_budget =
/// 1500` думе остаётся 827 ток. (1654 симв. на 9 элементов) — модель обрезает
/// разбор посреди слова почти на каждом живом ходе. Бюджет агента поднимается
/// до `резерв конверта + reasoning_budget` (2721 → 3000 симв. думы): глобальный
/// `config.max_gen_tokens` НЕ меняется, другие агенты не затронуты.
///
/// `reasoning_budget == 0` (флаг отключён/облако/фолбэк) — бюджет не трогаем:
/// поднимать нечего, дума и так не ограничена движком. `agent.think_budget_chars`
/// (явный потолок автора) тоже снимает причину подъёма — но формула безопасна
/// и при нём: потолок дума-грамматики не станет больше объявленного.
pub(crate) fn effective_signal_max_gen(
    max_gen_tokens: usize,
    signal_contract: Option<&SignalContract>,
    engine: &LlmEngine,
) -> usize {
    let Some(contract) = signal_contract else {
        return max_gen_tokens;
    };
    if !has_slot_verdict_plan(&contract.value_schema) {
        return max_gen_tokens;
    }
    let reasoning_budget = engine.reasoning_budget() as usize;
    if reasoning_budget == 0 {
        return max_gen_tokens;
    }
    let contract_floor = contract_envelope_tokens(&contract.value_schema) + reasoning_budget;
    max_gen_tokens.max(contract_floor)
}

/// Применение грамматики к ПЕРВОМУ вызову LLM (consume-and-clear в движке).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_grammar_to_engine<L: Fn(String)>(
    engine: &LlmEngine,
    agent: &AgentProfile,
    agent_grammar: Option<&String>,
    is_hybrid: bool,
    signal_contract: Option<&SignalContract>,
    signal_think_budget: Option<usize>,
    grammars_dir: &Path,
    log_cb: &L,
) {
    // ── Применение per-agent GBNF к ПЕРВОМУ вызову LLM (consume-and-clear в движке):
    // докачки/компакты/результаты инструментов идут уже с базовой грамматикой.
    // Сигнальные агенты (signals/root.schema.json) отвечают под Method 3 гибридной GBNF
    // (docs/gbnf.md): think-block + JSON, disable_reasoning для Method 3 не включается.
    // agent_grammar / is_hybrid / hybrid_gbnf вычислены ВЫШЕ (перед build_system_prompt).
    if let Some(gbnf) = agent_grammar {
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
    } else if let Some(contract) = signal_contract {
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
            // Отчётные поля = дум-блок + слоты вердикта (пары eN/eN_text
            // и target у валидатора): в логе числа разделяются, чтобы
            // «полей: 19» не читалось как «дум: 19».
            let total_slots = draft_count_for_contract(&contract.value_schema);
            let think_slots = think_slot_count(&contract.value_schema);
            let anchored = slot_anchor_labels(&contract.value_schema, total_slots).is_some();
            let slots_note = if total_slots > think_slots {
                format!(
                    "{} общий дум-блок + {} слотов вердикта без дум-тела",
                    think_slots,
                    total_slots - think_slots
                )
            } else {
                format!("{} дум-блок", think_slots)
            };
            log_cb(format!("🎯 Агент '{}': применена гибридная GBNF-грамматика (<think> + JSON, поля вердикта защищены), граница размышления: {:?} симв ({}), слотов отчёта: {} ({}, {}) ", agent.id, signal_think_budget, if agent.think_budget_chars.is_some() { "frontmatter" } else { "авто-расчёт от бюджетов движка" }, total_slots, slots_note, if anchored { "общий think-блок, затем слоты вердикта с метками Element N" } else { "свободные" }));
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
}

/// Активная грамматика для восстановления после `generate_chat()` (consume-and-clear).
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn compute_active_grammar(
    is_hybrid: bool,
    agent_grammar: Option<&String>,
    signal_contract: Option<&SignalContract>,
    signal_think_budget: Option<usize>,
) -> Option<GrammarSpec> {
    // Для гибридов = None: цикл живёт на native tools БЕЗ грамматики (иначе
    // restore_grammar() применял бы strict-GBNF на каждой итерации и блокировал
    // tool_calls); их GBNF применяется только в вердиктном пассе (см. ниже).
    if is_hybrid {
        None
    } else if let Some(gbnf) = agent_grammar {
        Some(GrammarSpec {
            gbnf: Some(gbnf.clone()),
            json_schema: None,
        })
    } else if let Some(contract) = signal_contract {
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
    }
}
