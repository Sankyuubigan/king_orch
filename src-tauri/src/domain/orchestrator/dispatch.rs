use super::*;
use crate::domain::agent_manager::AgentProfile;
use crate::domain::orchestrator::prompt::build_system_prompt;
use crate::domain::parsers::*; // parse_orchestrator_response, parse_tool_call, strip_tool_call, ParsedOrchestratorResponse
use crate::domain::signals::{
    build_cloud_signal_prompt_block, extract_signal_value_from_text, is_slot_verdict_contract,
    normalize_signal_value, validate_signal_value, SignalContract,
};
use crate::infra::*; // LlamaEngine, ChatMessage, LlmMessage, SubCall, ToolCallInfo, ModelParams, GrammarSpec, extract_model_filename, push_report
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Instant;

/// Медиа-инструменты движка изображений/видео, исполняемые локальным
/// диспетчером (без MCP). SSOT трёх ранее расходившихся условий: `upscale_image`
/// в них упускался и проваливался в «Инструмент 'upscale_image' не найден»
/// (см. tasks/21.10.26 …md §1.1, лог 00:57). Набор обязан совпадать с тем, что
/// исполняет пара `infra::execute_image_tool` / `infra::execute_video_tool`
/// (media.rs: "generate_image" | "edit_image" | "upscale_image";
/// video.rs: "generate_video"). Без "generate_video" здесь тул падал в
/// MCP-поиск (сервера «media» не существует) и отвечал «Инструмент не найден».
fn is_media_tool(tool: &str) -> bool {
    matches!(tool, "generate_image" | "edit_image" | "upscale_image" | "generate_video")
}

/// 3D-инструменты движка trellis.cpp (§1 AGENTS.md): исполняются парой
/// `infra::execute_mesh_tool` / реестра артефактов сессии. Набор обязан
/// совпадать с исполняемым (mesh.rs: "generate_mesh") — симметрично
/// is_media_tool.
fn is_mesh_tool(tool: &str) -> bool {
    matches!(tool, "generate_mesh")
}

/// Риг-тулы (этап 2, PRP «Риггинг skin-tokens.md») — тот же класс честных
/// стопов, что у mesh (сетап-ошибка движка риггинга не лечится ретраем).
fn is_rig_tool(tool: &str) -> bool {
    matches!(tool, "rig_mesh")
}

/// Нормализация пути для сравнения с allow-read списком (Windows: сепаратор
/// и регистр не значимы; паттерн ffmpeg.rs::normalized_path).
fn normalized_mesh_path(path: &str) -> String {
    path.replace('/', "\\").to_ascii_lowercase()
}

/// Узкая санитизация сохраняемого тела мысли (ТЗ спеца, Задача 4): удаляет
/// ТОЛЬКО сами литералы тегов `</?think[^>]*>` и одиночные канальные маркеры
/// (`<|channel>`, `<channel|>`, `</|channel>`, `<|turn>`), БЕЗ `.*$` —
/// текст после случайно вложенного `<think>` СОХРАНЯЕТСЯ. Категорически НЕ
/// `clean_thought_tags` (там `(?s)<think[^>]*>.*$` сносит всё до конца).
/// Схлопывает `\n{3,}` → `\n\n`, делает trim.
fn sanitize_thought_body(s: &str) -> String {
    let mut out = s.to_string();
    if let Ok(re) = regex::Regex::new(r"(?is)</?think[^>]*>") {
        out = re.replace_all(&out, "").to_string();
    }
    for marker in ["<|channel>", "<channel|>", "</|channel>", "<|turn>"] {
        out = out.replace(marker, "");
    }
    if let Ok(re) = regex::Regex::new(r"\n{3,}") {
        out = re.replace_all(&out, "\n\n").to_string();
    }
    out.trim().to_string()
}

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

/// Тексты guard-ретрая за недоставленный обязательный сигнал: маркер в цепочку
/// действий (юзеру) + подсказка модели (llm_messages). Чистая функция —
/// тестируется без движка.
///
/// Слотовый контракт (Вариант B): подсказка — SSOT-блок
/// [`build_cloud_signal_prompt_block`] (те же якоря, что в попытке 1), БЕЗ
/// требования emit_signal — промпт попытки 1 сам говорит «emit_signal вызывать
/// НЕ нужно», противоречивый фидбек устранён (инцидент 09.11.2026: dots по
/// слотовому промпту писала прозу, guard же требовал конверт). Конвертный
/// контракт — прежние тексты дословно.
fn signal_retry_texts(contract: &SignalContract, attempt: usize) -> (String, String) {
    if is_slot_verdict_contract(&contract.value_schema) {
        let marker = format!(
            "⚠️ СИГНАЛ НЕ СОБРАН (попытка {}): в ответе нет машиночитаемых слотовых вердиктов контракта \"{}\" — вердикт не получен. Ответ возвращён модели на доработку.",
            attempt, contract.key
        );
        let hint = format!(
            "⚠️ Твой предыдущий ответ (выше) не содержал машиночитаемых слотовых вердиктов — сигнал из него собрать не удалось, это ОШИБКА. Повтори ответ строго по формату ниже; после КАЖДОЙ строки-якоря обязана идти пара \"имя_поля\": <вердикт>.\n{}",
            build_cloud_signal_prompt_block(contract)
        );
        (marker, hint)
    } else {
        (
            format!(
                "⚠️ СИГНАЛ НЕ ДОСТАВЛЕН (попытка {}): ответ модели не содержал обязательного вызова emit_signal (\"{}\") — вердикт не получен. Ответ возвращён модели на доработку.",
                attempt, contract.key
            ),
            format!(
                "⚠️ Твой предыдущий ответ (выше) НЕ содержал обязательного вызова инструмента emit_signal с ключом \"{}\" — результат не доставлен, это ОШИБКА. Прозаический вердикт вместо вызова инструмента не принимается. Выдай ВЕСЬ результат ТОЛЬКО вызовом emit_signal: {{\"tool\": \"emit_signal\", \"arguments\": {{\"key\": \"{}\", \"value\": <результат по контракту>}}}}.",
                contract.key, contract.key
            ),
        )
    }
}

/// Управляющий сигнал цикла `run_agent_node`: как продолжить после
/// вызова `execute_tool_call` / `handle_subagent_call`.
pub(crate) enum DispatchCtl {
    /// Продолжить цикл со следующей итерацией (бывший `continue`).
    Continue,
    /// Прервать цикл и вернуть `ctx.final_response` (бывший `break`).
    Break,
    /// Немедленно вернуть значение из `run_agent_node`.
    #[allow(dead_code)]
    Return(String),
}

/// Всё разделяемое состояние цикла `run_agent_node` (иммутабельные ссылки +
/// мутабельные поля). Позволяет выносить блоки цикла в отдельные методы без
/// передачи десятков аргументов.
pub(crate) struct RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    // ── иммутабельные (ссылки / Arc / значения) ──
    pub(crate) engine: &'a LlmEngine,
    pub(crate) agent: &'a AgentProfile,
    pub(crate) agents: &'a [AgentProfile],
    pub(crate) model_params: &'a ModelParams,
    pub(crate) format_type: &'a str,
    pub(crate) cancel_flag: Arc<AtomicBool>,
    pub(crate) stream_meta: Arc<Mutex<StreamMeta>>,
    pub(crate) prompt_log: Option<PathBuf>,
    pub(crate) depth: usize,
    pub(crate) has_tools_for_prompt: bool,
    pub(crate) all_tools: Vec<(String, String, Value)>,
    pub(crate) log_cb: L,
    pub(crate) status_cb: S,
    pub(crate) subcall_cb: C,
    pub(crate) bins_dir: &'a Path,
    pub(crate) grammars_dir: &'a Path,
    pub(crate) session_id: String,
    pub(crate) request_media: Arc<RequestMedia>,
    pub(crate) image_artifacts: Arc<ImageArtifactRegistry>,
    pub(crate) workspace_root: PathBuf,
    /// Авто-зона записи пайплайна (обычно == workspace_root; для аналитического —
    /// <workspace_root>/.agents_workspace).
    pub(crate) write_root: PathBuf,
    /// Поведение при записи вне write_root (Prompt | Deny).
    pub(crate) write_outside: crate::infra::WriteOutside,
    pub(crate) approver: Arc<crate::infra::PermissionApprover>,
    // ── мутабельные (владение / &mut-ссылки) ──
    pub(crate) llm_messages: Vec<LlmMessage>,
    pub(crate) messages: &'a mut Vec<ChatMessage>,
    pub(crate) msg_counter: &'a mut u32,
    pub(crate) all_sub_calls: &'a mut Vec<SubCall>,
    pub(crate) final_response: String,
    /// Полный текст размышлений Phase 1 агента — попадает в SubCall.thinking
    /// (отчёт сабагента в GUI). Не режется лимитом THOUGHT_STORE_MAX_CHARS.
    pub(crate) phase1_thinking: Option<String>,
    pub(crate) tool_calls: Vec<ToolCallInfo>,
    pub(crate) consecutive_failed_tools: usize,
    pub(crate) spill_idx: u32,
    pub(crate) consecutive_incomplete: usize,
    /// Сколько раз подряд модель выдала ТОЛЬКО думатель (reasoning) без видимого
    /// ответа. Защита от зацикливания: после лимита — ошибка агента.
    pub(crate) thinking_no_answer: usize,
    pub(crate) consecutive_invalid_targets: usize,
    pub(crate) last_thinking_len: isize,
    pub(crate) stalled_continuations: usize,
    pub(crate) signal_saved: bool,
    pub(crate) signal_analysis: String,
    /// Буфер для сигнала: сохраняется здесь вместо messages[], чтобы
    /// caller мог сохранить [thought, signal] в правильном порядке.
    pub(crate) pending_signal: Option<ChatMessage>,
    /// Контракт сигнала агента (signals/root.schema.json), если агент — emit-агент.
    /// Используется для ЧЕСТНОЙ валидации формы сигнала (см. docs/SIGNAL_CONTRACTS.md):
    /// если модель прислала неверное/пустое обязательное поле — возвращаем ей ошибку
    /// на retry вместо тихого обрыва маршрутизации.
    pub(crate) signal_contract: Option<SignalContract>,
    pub(crate) continuation_count: usize,
    pub(crate) continuation_restarts: usize,
    /// Перегенерации «начисто» при рестарте-классе докачки (кап MAX_RESTART_REGENS).
    pub(crate) restart_regens: usize,
    pub(crate) continuation_raw: String,
    pub(crate) continuation_mark: Option<usize>,
    /// Вид активной докачки: false — размышления (компакт разрешён, склейка через
    /// '\n'), true — видимый ОТВЕТ (чистый prefill без компакта, прямая склейка
    /// без форсированного '\n', пустой EOS = успешное завершение). Ставится в
    /// run_agent_node на call-site докачки.
    pub(crate) continuation_is_answer: bool,
    pub(crate) action_found: bool,
    pub(crate) thought_logged: bool,
    /// Per-agent GBNF-грамматика (загружена из agents/*/grammars/<agent_id>.gbnf).
    /// Хранится для повторного применения после каждого tool call
    /// (take_pending_grammar() consume-and-clear сбрасывает грамматику).
    #[allow(dead_code)] // поле контекста под будущий apply-путь грамматик
    pub(crate) agent_grammar: Option<String>,
    /// Активная грамматика для текущего агента (signal envelope или per-agent GBNF).
    /// Используется restore_grammar() для единообразного восстановления после
    /// каждого generate_chat(), tool call, retry. Единая точка вместо 7+ ручных вызовов.
    pub(crate) active_grammar: Option<GrammarSpec>,
    /// Инструменты (OpenAI tools[]) для нативного tool-calling. Some для native
    /// агентов (папки coder/research с реальными тулами); None — legacy/чистые.
    /// Устанавливаются в движок через restore_tools() (consume-and-clear).
    pub(crate) native_tools: Option<Vec<ToolDefinition>>,
    /// Хотя бы один нативный tool-call реально выполнен (для GUARD «финал без тулов»).
    pub(crate) native_used: bool,
    /// Хотя бы один prompt-based тул (legacy-конверт) реально выполнен успешно —
    /// симметрично `native_used`, но для агентов без OpenAI tools[] на wire
    /// (video_maker, image_generator, …). Состояние «инструмент был вызван»,
    /// которого не существовало: без него «финал текстом без единого тула»
    /// у тул-оператора не отличался от легитимного текстового ответа.
    pub(crate) prompt_tool_used: bool,
    /// Сколько раз GUARD уже попросил модель вызвать инструмент вместо финального текста
    /// (макс. 2 — потом финальный текст принимается как есть).
    pub(crate) native_final_retries: usize,
    /// Ретраи GUARD за недоставленный обязательный сигнал (контракт emit_signal).
    pub(crate) signal_final_retries: usize,
    /// Per-agent GBNF (строка) для ГИБРИДНЫХ агентов (qa_diagnost/arch_reviewer):
    /// применяется ТОЛЬКО в финальном вердиктном grammar-пассе после цикла.
    /// В цикле strict-GBNF не применяется (блокирует нативные tool_calls).
    pub(crate) hybrid_gbnf: Option<String>,
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Восстанавливает активную грамматику в движке после generate_chat()
    /// (consume-and-clear), tool call, retry или continuation.
    /// Единая точка вместо 7+ ручных вызовов set_grammar().
    pub(crate) fn restore_grammar(&self) {
        if let Some(ref spec) = self.active_grammar {
            self.engine.set_grammar(Some(spec.clone()));
        }
    }

    /// Восстанавливает нативные инструменты (OpenAI tools[]) для следующего
    /// generate_chat() (consume-and-clear). Вызывается вместе с restore_grammar()
    /// на каждой итерации цикла native-агентов.
    pub(crate) fn restore_tools(&self) {
        if let Some(tools) = &self.native_tools {
            if !tools.is_empty() {
                self.engine.set_tools(Some(tools.clone()));
            }
        }
    }

    /// SSOT пуска think-тел в чат: ОДИН прогон агента = ОДНО thought-сообщение.
    /// Черновики слотов сигнального контракта (drafts-блок, по слоту на элемент
    /// — e1…e9 валидатора) склеиваются в один текст "\n\n": раньше каждый слот
    /// пушился отдельным сообщением, и один вызов валидатора рисовался N
    /// строками чата. Бюджеты прежние: THOUGHT_STORE_MAX_CHARS режет КАЖДОЕ
    /// тело в ЛОГЕ (суммарный объём не растёт), в messages[] и phase1_thinking
    /// идёт полный склеенный текст (как раньше — полные тела). Возвращает
    /// true, если запись добавлена (bodies непусты); пустой список ничего
    /// не трогает (phase1_thinking не перезатирается).
    pub(crate) fn push_thinking_message(
        &mut self,
        bodies: &[String],
        label: &str,
        elapsed_sec: f32,
    ) -> bool {
        if bodies.is_empty() {
            return false;
        }
        // Гигиена мыслей на границе сохранения (ТЗ спеца, Задача 4): тела
        // проходят узкую санитизацию тегов; текст после вложенного `<think>`
        // сохраняется. Пустые после чистки тела отфильтровываются.
        let clean_bodies: Vec<String> = bodies
            .iter()
            .map(|b| sanitize_thought_body(b))
            .filter(|b| !b.is_empty())
            .collect();
        if clean_bodies.is_empty() {
            return false;
        }
        let full = clean_bodies.join("\n\n");
        let loggable = clean_bodies
            .iter()
            .map(|t| safe_truncate(t, THOUGHT_STORE_MAX_CHARS))
            .collect::<Vec<_>>()
            .join("\n\n");
        self.phase1_thinking = Some(full.clone());
        (self.log_cb)(format!(
            "💭 Мысль {} [d={}] ({}) [⏱{:.1}с]: {}",
            self.agent.name, self.depth, label, elapsed_sec, loggable
        ));
        self.messages.push(ChatMessage {
            id: Some(format!("msg_{}", self.msg_counter)),
            msg_type: "thought".to_string(),
            content: full,
            sub_calls: None,
            author: Some(self.agent.id.clone()),
            model: Some(extract_model_filename(self.engine.model_path())),
            time_sec: None,
            attachments: None,
            phase: Some(1),
            author_name: Some(self.agent.name.clone()),
        });
        *self.msg_counter += 1;
        true
    }

    /// Детерминированная fallback-экстракция сигнала из текста (БЕЗ LLM-вызова):
    /// агент должен звать emit_signal нативно, но если он этого не сделал, а
    /// контракт есть — экстракция по допустимым значениям контракта (ключ-
    /// привязка + required-гейт, signals.rs — мусор не изготавливается). Успех:
    /// pending_signal (единый канал доставки в signal bus + messages[]) +
    /// signal_saved = true. Возвращает true, если сигнал извлечён.
    pub(crate) fn try_fallback_signal(&mut self, contract: &SignalContract, candidate: &str) -> bool {
        let user_text: String = self
            .messages
            .iter()
            .filter(|m| m.msg_type == "message" && m.author.as_deref() == Some("user"))
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let extract_input = format!("{}\n{}", user_text, candidate);
        let Some(value) = extract_signal_value_from_text(contract, &extract_input) else {
            return false;
        };
        // Единая точка нормализации+валидации (ТЗ спеца, Задача 2): fallback
        // НЕ обходит SSOT-валидатор — битую форму не сохраняем, работает
        // штатный GUARD-ретрай. Сохраняется нормализованное значение.
        let normalized = normalize_signal_value(&contract.value_schema, &value);
        if let Err(e) = validate_signal_value(contract, &normalized) {
            (self.log_cb)(format!(
                "📡 Fallback-экстракция '{}' отклонена валидатором: {}",
                contract.key, e
            ));
            return false;
        }
        let value = normalized;
        // Сигнал сохраняется КАК ИЗВЛЕЧЁН: агент-специфичной механики в движке
        // нет — доменные вычисления (напр. pattern_vector валидатора) делают
        // ноды custom_tool_call графа команды.
        let mut map = serde_json::Map::new();
        map.insert(contract.key.clone(), value.clone());
        let signal_msg = ChatMessage {
            id: Some(format!("msg_{}", *self.msg_counter)),
            msg_type: "signal".to_string(),
            content: serde_json::Value::Object(map).to_string(),
            sub_calls: None,
            author: Some(self.agent.id.clone()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: Some(2),
            author_name: Some(self.agent.name.clone()),
        };
        // Сигнал отдаём через pending_signal — единый канал доставки в
        // signal bus + messages[] (nodes.rs:518 для воркера, dispatch.rs:887
        // для сабагента). Прямой push в messages оставлял сигнал невидимым
        // для SignalRouter/ConditionRouter (баг «тихий обрыв графа»).
        *self.msg_counter += 1;
        self.pending_signal = Some(signal_msg);
        self.signal_saved = true;
        (self.log_cb)(format!(
            "📡 Сигнал '{}' извлечён из текста ответа (fallback): {}",
            contract.key, value
        ));
        true
    }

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

    /// Блок диспетчеризации инструментов: разбор `parse_tool_call` результата
    /// LLM, исполнение built-in / MCP-инструментов, обработка ошибок.
    ///
    /// Возвращает `DispatchCtl` (Continue = «продолжить цикл», Break = «вернуть
    /// final_response»). `Err` пробрасывается `?` — означает `return Err(..)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_tool_call(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        thought: &str,
        gen_start: Instant,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
        parse_target: &str,
        response: &str,
    ) -> Result<DispatchCtl, String> {
        self.action_found = true;
        self.consecutive_incomplete = 0;
        log_agent_thought(
            &self.log_cb,
            self.agent,
            "инструмент",
            tool_name,
            thought,
            gen_start.elapsed().as_secs_f32(),
            self.depth,
        );
        self.thought_logged = true;

        (self.status_cb)(format!("Выполнение {}...", tool_name), 60);
        let args_str = arguments.to_string();
        // Наблюдаемость формы конверта (Баг B, 21.11.2026): когда тул получает
        // пустые/чужие аргументы, ключи arriving-объекта сразу видны в логе —
        // без реконструкции по сырым выводам модели.
        let args_keys = arguments
            .as_object()
            .map(|o| {
                o.keys()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_else(|| "<не объект>".to_string());
        (self.log_cb)(format!(
            "🔧 Агент '{}' вызвал инструмент {}: keys=[{}] {}",
            self.agent.name,
            tool_name,
            args_keys,
            safe_truncate(&args_str, 200)
        ));
        // emit_signal — особый сигнальный инструмент (legacy-конверт): требует полного
        // цикла сигнала (валидация контракта, сохранение в сессию). Нативным агентам
        // (coder/research) не выдаётся — их инструменты фильтруются в mod.rs.
        if tool_name == "emit_signal" {
            return self.handle_emit_signal(
                arguments,
                thought,
                gen_start,
                raw_response,
                combined,
                parse_target,
                response,
                false,
                is_continuation,
            );
        }

        let (output, tool_found, tool_succeeded) = self.run_tool_core(tool_name, arguments);

        if !tool_found {
            // Проверка «модель спутала tool и target»: ссылка обязана резолвиться
            // как агент В КОМАНДЕ ВЫЗЫВАЮЩЕГО (legacy-режим адресует субагентов
            // локально: `frontend/shadow_worker` или `planner`). Молчаливого
            // сравнения по `id` больше нет — оно не отличило бы чужую команду.
            if crate::domain::agent_manager::resolve_agent(
                self.agents,
                self.agent.folder.as_deref(),
                tool_name,
            )
            .is_ok_and(|a| a.id != self.agent.id)
            {
                (self.log_cb)(format!("🔄 Синтаксическая ошибка: '{}' использовал 'tool' для вызова сабагента '{}' вместо 'target'.", self.agent.name, tool_name));
                if self.consecutive_failed_tools >= 3 {
                    self.final_response = format!("{} Синтаксическая ошибка (3 попытки): агент '{}' продолжает использовать 'tool' вместо 'target'. Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                    return Ok(DispatchCtl::Break);
                }
                self.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: if is_continuation {
                        combined.to_string()
                    } else {
                        raw_response.to_string()
                    },
                    ..Default::default()
                });
                self.continuation_raw.clear();
                self.continuation_mark = None;
                self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!("⚠️ ОШИБКА_СИНТАКСИСА: ты использовал 'tool' для вызова сабагента '{}'. Это сабагент, а не инструмент. Исправь: используй 'target'. Пример: {{\"thought\": \"...\", \"target\": \"{}\", \"task_or_response\": \"...\"}}.", tool_name, tool_name) , ..Default::default()});
                return Ok(DispatchCtl::Continue);
            }
        }

        if self.depth == 0 && tool_found && tool_name != "emit_signal" {
            let stored = safe_truncate(&output, THOUGHT_STORE_MAX_CHARS);
            self.messages.push(ChatMessage {
                id: Some(format!("msg_{}", self.msg_counter)),
                msg_type: "thought".to_string(),
                content: format!(
                    "🔧 Вызван инструмент {}: {}\nРезультат: {}",
                    tool_name,
                    safe_truncate(&args_str, 200),
                    stored
                ),
                sub_calls: None,
                author: Some(self.agent.id.clone()),
                model: Some(extract_model_filename(self.engine.model_path())),
                time_sec: None,
                attachments: None,
                phase: None,
                author_name: Some(self.agent.name.clone()),
            });
            *self.msg_counter += 1;
        }

        if !tool_found || !tool_succeeded {
            // Ресурсная ошибка image-движка (нет памяти) — не «плохие аргументы»:
            // повтор тем же способом бесполезен. Честный стоп сразу (§2.2, §1.7.1).
            if super::vram::is_resource_error(&output)
                && (is_media_tool(tool_name) || is_mesh_tool(tool_name) || is_rig_tool(tool_name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: tool_name.to_string(),
                    arguments: args_str,
                    result: output.clone(),
                });
                log::error!("Ресурсная ошибка image-тула '{}' (агент '{}'): {}", tool_name, self.agent.id, output);
                self.final_response = super::vram::resource_error_fatal(&self.agent.id, tool_name, &output);
                return Ok(DispatchCtl::Break);
            }
            // Детерминированная сетап-ошибка media-тула (бандл не скачан /
            // движок не установлен / бандла нет в каталоге): ни один ретрай не
            // меняет состояние диска, приказ «вызови СНОВА» порождал три
            // бессмысленных прогона и ложный финал про «лимит». Честный стоп сразу.
            if super::vram::is_setup_error(&output)
                && (is_media_tool(tool_name) || is_mesh_tool(tool_name) || is_rig_tool(tool_name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: tool_name.to_string(),
                    arguments: args_str,
                    result: output.clone(),
                });
                log::error!("Сетап-ошибка media-тула '{}' (агент '{}'): {}", tool_name, self.agent.id, output);
                self.final_response = super::vram::setup_error_fatal(&output);
                return Ok(DispatchCtl::Break);
            }
            self.consecutive_failed_tools += 1;
            if self.consecutive_failed_tools >= 3 {
                self.final_response = format!("{} Лимит неудачных вызовов инструмента ({}). Агент: '{}'. Инструмент: '{}'. Невозможно продолжить.", AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id, tool_name);
                return Ok(DispatchCtl::Break);
            }
            self.tool_calls.push(ToolCallInfo {
                tool_name: tool_name.to_string(),
                arguments: args_str,
                result: output.clone(),
            });
            self.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.to_string()
                } else {
                    raw_response.to_string()
                },
                ..Default::default()
            });
            self.continuation_raw.clear();
            self.continuation_mark = None;
            self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!("[РЕЗУЛЬТАТ ИНСТРУМЕНТА {}]:\n{}\n\n⚠️ Инструмент вернул ошибку. Проверь аргументы и вызови инструмент СНОВА с исправленными данными.", tool_name, output) , ..Default::default()});
            return Ok(DispatchCtl::Continue);
        }
        self.consecutive_failed_tools = 0;
        // Состояние «инструмент был успешно вызван» (prompt-канал) — GUARD
        // «финал без тулов» смотрит на него так же, как native-ветка на native_used.
        self.prompt_tool_used = true;
        self.tool_calls.push(ToolCallInfo {
            tool_name: tool_name.to_string(),
            arguments: args_str,
            result: output.clone(),
        });
        // Большие результаты — в spill-файл, модели отдаём выжимку (лечит
        // раздувание контекста). Счётчик spill_idx уникален в рамках вызова.
        let (model_output, _spilled) = spill_if_large(&output, &self.agent.id, self.spill_idx);
        self.spill_idx += 1;
        self.llm_messages.push(LlmMessage {
            role: "assistant".to_string(),
            content: if is_continuation {
                combined.to_string()
            } else {
                raw_response.to_string()
            },
            ..Default::default()
        });
        self.continuation_raw.clear();
        self.continuation_mark = None;
        self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!("[РЕЗУЛЬТАТ ИНСТРУМЕНТА {}]:\n{}\n\nЕсли задача выполнена — ответь ОБЫЧНЫМ ТЕКСТОМ.", tool_name, model_output) , ..Default::default()});
        Ok(DispatchCtl::Continue)
    }

    /// Чистое исполнение ОДНОГО инструмента (код-тулы/MCP/todo/read_spill) БЕЗ
    /// изменений истории сообщений и счётчиков. Единое ядро для legacy-конверта
    /// (execute_tool_call) и нативного OpenAI tools[] (execute_native_tool_calls).
    /// Применяет плагин-слой on_tool_result и пишет диагностический лог результата.
    /// Возвращает (output, found).
    fn run_tool_core(&mut self, tool_name: &str, arguments: &Value) -> (String, bool, bool) {
        let mut tool_output = None;
        let mut tool_found = false;
        let mut tool_succeeded = false;
        if tool_name == "read_spill" {
            // Встроенный инструмент дочитки больших результатов инструментов.
            tool_found = true;
            let p = arguments
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let offset = arguments.get("offset").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let limit = arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(16000) as usize;
            match read_spill_file(&p, offset, limit) {
                Ok(content) => {
                    tool_output = Some(content);
                    tool_succeeded = true;
                }
                Err(e) => {
                    tool_output = Some(format!("Ошибка read_spill: {}", e));
                }
            }
        } else if tool_name == "todo_write" || tool_name == "todo_list" {
            // 4.1: opt-in чек-лист задач (доступен только агентам coder/research).
            tool_found = true;
            let result = run_todo_tool(tool_name, arguments, &mut *self.messages, &self.agent.id);
            tool_output = Some(result);
            tool_succeeded = true;
        } else if crate::infra::tools::is_code_tool_reference(tool_name) {
            // 🛠 Инструменты кодинга (SSOT в infra::tools::all_tools): read/grep/glob/
            // list_directory (read-only, авто) + write/edit/bash (мутаторы: внутри
            // корня — авто, вне — плашка пользователя). Перед MCP-поиском.
            tool_found = true;
            // Capability-проверка (дефенс-ин-депс): агент может вызвать ТОЛЬКО
            // тулы, которые ему выданы в промпт (all_tools). code_read-агент не
            // должен получить write_file/edit_file/bash даже если модель
            // «угадала» имя — пустой промпт не должен вскрывать capability.
            let granted = crate::infra::tools::is_tool_granted(&self.all_tools, tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}' (не выдан в capabilities; вероятно, у агента только code_read, а {} — мутатор).",
                    tool_name, self.agent.id, tool_name
                ));
            } else {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::tools::execute_tool(tool_name, arguments, &code_ctx) {
                    Ok(res) => {
                        tool_output = Some(res);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Err(e) => {
                        tool_output = Some(format!("Ошибка '{}': {}", tool_name, e));
                    }
                }
            }
        } else if is_media_tool(tool_name) {
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "media" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            }
            if tool_output.is_none() && tool_name == "generate_image" && !self.request_media.current_attachments().is_empty() {
                tool_output = Some(super::vram::tool_error_to_output(
                    tool_name,
                    crate::infra::ToolError::Usage(
                        "К текущему запросу прикреплены изображения. Используйте 'edit_image' или 'upscale_image' с указанием 'source_image_ids' вместо генерации с нуля.".to_string()
                    ),
                ));
            }
            let mut selected_attachments = Vec::new();
            if tool_output.is_none() && matches!(tool_name, "edit_image" | "upscale_image") {
                let requested_ids = arguments
                    .get("source_image_ids")
                    .and_then(serde_json::Value::as_array)
                    .map(|ids| {
                        ids.iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                log::debug!(
                    "[media] Resolving source_image_ids for agent '{}': ids={:?}",
                    self.agent.id,
                    requested_ids
                );
                match self
                    .request_media
                    .resolve_arguments(arguments, &*self.messages)
                {
                    Ok(attachments) => {
                        log::info!(
                            "[media] Resolved source_image_ids for agent '{}': requested={} resolved={}",
                            self.agent.id,
                            requested_ids.len(),
                            attachments.len()
                        );
                        selected_attachments = attachments;
                    }
                    Err(error) => {
                        tool_output = Some(super::vram::tool_error_to_output(
                            tool_name,
                            crate::infra::ToolError::Usage(error),
                        ));
                    }
                }
            }
            // generate_video: явная роль картинки (§00.2, video_image_gate_error).
            // source_image_ids опционален (t2va — видео с нуля), поэтому общий
            // resolve_arguments (там ключ обязателен) не подходит. Молча терять
            // данные юзера запрещено, но и молча делать вложение первым кадром
            // нельзя: эскиз-референс обязан уезжать в t2va (image_usage:"reference").
            if tool_output.is_none() && tool_name == "generate_video" {
                let image_usage = arguments.get("image_usage").and_then(|v| v.as_str());
                if let Some(error) = crate::infra::video_image_gate_error(
                    image_usage,
                    arguments.get("source_image_ids").is_some(),
                    !self.request_media.current_attachments().is_empty(),
                ) {
                    tool_output = Some(super::vram::tool_error_to_output(
                        tool_name,
                        crate::infra::ToolError::Usage(error),
                    ));
                } else if arguments.get("source_image_ids").is_some() {
                    match self
                        .request_media
                        .resolve_arguments(arguments, &*self.messages)
                    {
                        Ok(attachments) => {
                            log::info!(
                                "[media] Resolved source_image_ids for video agent '{}': resolved={}",
                                self.agent.id,
                                attachments.len()
                            );
                            selected_attachments = attachments;
                        }
                        Err(error) => {
                            tool_output = Some(super::vram::tool_error_to_output(
                                tool_name,
                                crate::infra::ToolError::Usage(error),
                            ));
                        }
                    }
                }
            }
            if tool_output.is_none() {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                let was_suspended = self.engine.suspend_for_external_compute();
                if was_suspended {
                    (self.log_cb)("⏸ LLM-движок выгружен из VRAM на время генерации изображения (KV-кэш будет потерян)".to_string());
                    log::info!("⏸ LLM suspend перед '{}' (агент '{}')", tool_name, self.agent.id);
                }
                // media-тулы (image → video фолбэк): None = не media, дальше generic path.
                // VRAM-suspend общий: spawn движка генерации выгружает chat-движок.
                let image_result =
                    crate::infra::execute_image_tool(
                        tool_name,
                        arguments,
                        &code_ctx,
                        &selected_attachments,
                    )
                    .or_else(|| {
                        crate::infra::execute_video_tool(
                            tool_name,
                            arguments,
                            &code_ctx,
                            &selected_attachments,
                        )
                    });
                if was_suspended {
                    match self.engine.resume_after_external_compute() {
                        Ok(()) => {
                            (self.log_cb)("▶ LLM-движок перезапущен после генерации изображения".to_string());
                            log::info!("▶ LLM resume после '{}' (агент '{}')", tool_name, self.agent.id);
                        }
                        Err(error) => {
                            (self.log_cb)(format!("⚠️ Не удалось перезапустить LLM после генерации: {}", error));
                            log::error!("LLM resume после '{}' не удался: {}", tool_name, error);
                        }
                    }
                }
                match image_result {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка media-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): у NotFound/Usage/Forbidden есть
                        // конкретная причина в Display («Не найдено: Активный бандл …
                        // скачан не полностью … Скачайте его в Настройки …») — маскировать
                        // её «внутренней ошибкой» = ложь, из-за которой агент гонял
                        // ретраи детерминированного отказа. Обезличенный текст остаётся
                        // только для Io/Timeout (их причина всегда в логе).
                        if super::vram::is_resource_error(&raw_error)
                            || super::vram::is_honest_tool_error(&error)
                        {
                            tool_output =
                                Some(super::vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка media-движка",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if tool_name == "mesh_concept_prompt" {
            // 🧊 Text→3D сборка промпта концепта: read-only строковая функция
            // (SSOT шаблонов — core плагина). Без резолва вложений (их нет) и
            // БЕЗ VRAM-suspend — GPU не трогает; ошибки Usage идут в общую
            // механику ретраев с фидбэком.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "mesh" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                tool_output = Some(
                    match crate::infra::execute_mesh_tool(tool_name, arguments, &code_ctx, &[]) {
                        Some(Ok(output)) => output,
                        Some(Err(error)) => {
                            super::vram::tool_error_to_output(tool_name, error)
                        }
                        None => format!("Ошибка '{}': не найден.", tool_name),
                    },
                );
            }
        } else if is_mesh_tool(tool_name) {
            // 🧊 3D-тул (§1 AGENTS.md, паттерн media): источник — РОВНО одно
            // изображение. Резолв source_image_ids: каталог изображений
            // (req_NN/hist_NN/легаси-hex); фолбэк — реестр артефактов сессии
            // (id "artifact_N" от edit_image этого же хода: кросс-тул ЧТЕНИЕ
            // источника легально, attach остаётся строгим — resolve по тулу).
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "mesh" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            }
            let mut selected_attachments = Vec::new();
            if tool_output.is_none() {
                let source_ids = arguments
                    .get("source_image_ids")
                    .and_then(serde_json::Value::as_array)
                    .map(|ids| {
                        ids.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if source_ids.is_empty() {
                    tool_output = Some(super::vram::tool_error_to_output(
                        tool_name,
                        crate::infra::ToolError::Usage(
                            "source_image_ids обязателен: выбери один ID из списка доступных изображений"
                                .to_string(),
                        ),
                    ));
                } else {
                    match self.request_media.resolve(&source_ids, &*self.messages) {
                        Ok(attachments) => selected_attachments = attachments,
                        Err(catalog_error) => {
                            let mut fallback = Vec::with_capacity(source_ids.len());
                            let mut failed: Option<String> = None;
                            for id in &source_ids {
                                match self.image_artifacts.resolve_any(id) {
                                    Ok(path) => {
                                        match crate::infra::tools::media::image_path_to_attachment(&path) {
                                            Ok(attachment) => fallback.push(attachment),
                                            Err(error) => {
                                                failed = Some(error);
                                                break;
                                            }
                                        }
                                    }
                                    Err(registry_error) => {
                                        failed = Some(format!(
                                            "ID '{}' не разрешён: каталог изображений — {}; артефакты сессии — {}",
                                            id, catalog_error, registry_error
                                        ));
                                        break;
                                    }
                                }
                            }
                            match failed {
                                Some(error) => tool_output = Some(super::vram::tool_error_to_output(
                                    tool_name,
                                    crate::infra::ToolError::Usage(error),
                                )),
                                None => selected_attachments = fallback,
                            }
                        }
                    }
                }
            }
            if tool_output.is_none() {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                let was_suspended = self.engine.suspend_for_external_compute();
                if was_suspended {
                    (self.log_cb)("⏸ LLM-движок выгружен из VRAM на время 3D-генерации (KV-кэш будет потерян)".to_string());
                    log::info!("⏸ LLM suspend перед '{}' (агент '{}')", tool_name, self.agent.id);
                }
                let mesh_result =
                    crate::infra::execute_mesh_tool(tool_name, arguments, &code_ctx, &selected_attachments);
                if was_suspended {
                    match self.engine.resume_after_external_compute() {
                        Ok(()) => {
                            (self.log_cb)("▶ LLM-движок перезапущен после 3D-генерации".to_string());
                            log::info!("▶ LLM resume после '{}' (агент '{}')", tool_name, self.agent.id);
                        }
                        Err(error) => {
                            (self.log_cb)(format!("⚠️ Не удалось перезапустить LLM после 3D-генерации: {}", error));
                            log::error!("LLM resume после '{}' не удался: {}", tool_name, error);
                        }
                    }
                }
                match mesh_result {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка mesh-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): у NotFound/Usage причина в
                        // Display (префлайт с инструкцией установки, валидация
                        // аргументов) — маскировать «внутренней ошибкой» = ложь.
                        if super::vram::is_resource_error(&raw_error)
                            || super::vram::is_honest_tool_error(&error)
                        {
                            tool_output = Some(super::vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка 3D-движка",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if is_rig_tool(tool_name) {
            // 🧩 Риггинг (этап 2, PRP «Риггинг skin-tokens.md»): источник —
            // РОВНО один GLB. Резолв source_mesh_ids: реестр артефактов
            // сессии (id "artifact_N" от generate_mesh/rig_mesh — кросс-тул
            // ЧТЕНИЕ источника легально, attach остаётся строгим — resolve по
            // тулу); фолбэк — allow-read вложение юзера (точный путь из
            // каталога {{ mesh_files }}, гейт §00.2: сравнение с
            // current_attachment_paths, произвольные пути диска недоступны).
            // VRAM-suspend не нужен: skintokens-cli — CPU-процесс.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "rig" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            }
            let mut selected_attachments = Vec::new();
            if tool_output.is_none() {
                let source_ids = arguments
                    .get("source_mesh_ids")
                    .and_then(serde_json::Value::as_array)
                    .map(|ids| {
                        ids.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if source_ids.is_empty() {
                    tool_output = Some(super::vram::tool_error_to_output(
                        tool_name,
                        crate::infra::ToolError::Usage(
                            "source_mesh_ids обязателен: выбери один GLB — artifact_N из \
                             результата generate_mesh/rig_mesh или путь файла из каталога \
                             [GLB ЧАТА]"
                                .to_string(),
                        ),
                    ));
                } else {
                    let allowed_sources = self.request_media.current_attachment_paths();
                    let mut failed: Option<String> = None;
                    for id in &source_ids {
                        let resolved = if let Ok(path) = self.image_artifacts.resolve_any(id) {
                            Some(crate::infra::tools::rig::rigged_path_to_attachment(&path))
                        } else if let Some(allowed) = allowed_sources
                            .iter()
                            .find(|a| normalized_mesh_path(a) == normalized_mesh_path(id))
                        {
                            Some(crate::infra::tools::rig::rigged_path_to_attachment(allowed))
                        } else {
                            failed = Some(format!(
                                "ID '{}' не разрешён: источник — artifact_N из результатов \
                                 generate_mesh/rig_mesh этой сессии ИЛИ точный путь файла из \
                                 каталога [GLB ЧАТА]",
                                id
                            ));
                            None
                        };
                        match resolved {
                            None => break,
                            Some(Ok(att)) => selected_attachments.push(att),
                            Some(Err(error)) => {
                                failed = Some(error);
                                break;
                            }
                        }
                    }
                    if let Some(error) = failed {
                        tool_output = Some(super::vram::tool_error_to_output(
                            tool_name,
                            crate::infra::ToolError::Usage(error),
                        ));
                    }
                }
            }
            if tool_output.is_none() {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                let rig_result = crate::infra::execute_rig_tool(
                    tool_name,
                    arguments,
                    &code_ctx,
                    &selected_attachments,
                );
                match rig_result {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка rig-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): у NotFound/Usage причина в
                        // Display (префлайт с инструкцией установки, валидация
                        // аргументов) — маскировать «внутренней ошибкой» = ложь.
                        if super::vram::is_resource_error(&raw_error)
                            || super::vram::is_honest_tool_error(&error)
                        {
                            tool_output = Some(super::vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка риггинга",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_excel_tool(tool_name) {
            // 📊 Excel-тулы (SSOT в excel-tools): inspect/read (readonly) +
            // apply/audit/render/convert. Источники — allow-read вложения юзера
            // и outputs сессии (гейт внутри execute_excel_tool). VRAM-suspend
            // не нужен: soffice — CPU-процесс, с движком не конфликтует.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "excel" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                let allowed_sources = self.request_media.current_attachment_paths();
                match crate::infra::execute_excel_tool(tool_name, arguments, &code_ctx, &allowed_sources)
                {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка excel-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): Usage/NotFound/Forbidden несут
                        // конкретную причину — маскировать её «внутренней ошибкой»
                        // нельзя (иначе агент гоняет ретраи детерминированного отказа).
                        if super::vram::is_resource_error(&raw_error)
                            || super::vram::is_honest_tool_error(&error)
                        {
                            tool_output =
                                Some(super::vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка excel-обработки",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_ffmpeg_tool(tool_name) {
            // 🎬 FFmpeg-тулы (SSOT-ядро — плагин plugin-ffmpeg-wrapper): probe
            // (ffprobe) + run (монтаж, результат рядом с исходником с
            // суффиксом). Гейт источников — внутри execute_ffmpeg_tool
            // (вложения юзера + артефакты сессии). VRAM-suspend не нужен:
            // ffmpeg — CPU-процесс, с движком не конфликтует.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "ffmpeg" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let media_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                let allowed_sources = self.request_media.current_attachment_paths();
                match crate::infra::execute_ffmpeg_tool(tool_name, arguments, &media_ctx, &allowed_sources)
                {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка ffmpeg-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): Usage/NotFound/Forbidden несут
                        // конкретную причину (включая stderr ffmpeg) — маскировать
                        // её «внутренней ошибкой» нельзя, иначе агент не исправит
                        // команду.
                        if super::vram::is_resource_error(&raw_error)
                            || super::vram::is_honest_tool_error(&error)
                        {
                            tool_output =
                                Some(super::vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка ffmpeg-обработки",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_web_tool(tool_name) {
            // 🌐 Веб-поиск (SSOT-ядро — крейт web-tools): нативная замена MCP
            // web_search.ts, контракт модели прежний (имя/schema/формат вывода).
            // Кеш и статистика движков — в bins_dir (преемственность с TS).
            // VRAM-suspend не нужен: HTTP-запросы, с движком не конфликтуют.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "web" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let web_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_web_tool(tool_name, arguments, &web_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        log::error!(
                            "Ошибка web-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        // Честный текст (core §2.2): обе ошибки web-tools
                        // (Usage из Input, Io из Network) несут конкретную
                        // причину для модели — отдаём текст как есть.
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_browser_tool(tool_name) {
            // 🌐 Браузер (SSOT-ядро — крейт browser-tools): нативная замена MCP
            // browser.ts, контракт модели прежний. Chrome — процесс, управление CDP.
            // Desktop-only: на Android is_browser_tool всегда false.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "browser" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let browser_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_browser_tool(tool_name, arguments, &browser_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        log::error!(
                            "Ошибка browser-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_fetch_tool(tool_name) {
            // 🌐 Чтение веб-страниц (SSOT-ядро — крейт fetch-tools): нативная
            // замена MCP docs_fetcher.ts, контракт модели прежний. SSRF-гард
            // проверяет каждый хоп редиректа. Только сеть — VRAM-suspend не нужен.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "fetch" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let fetch_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_fetch_tool(tool_name, arguments, &fetch_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        log::error!(
                            "Ошибка fetch-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_assist_tool(tool_name) {
            // 🧰 Вспомогательные тулы (GetCurrentTime, ReadSection): нативная
            // замена MCP-серверов time.ts / markdown_section_reader.ts.
            // Только локальные вычисления и чтение файла — VRAM-suspend не нужен.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "assist" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let assist_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_assist_tool(tool_name, arguments, &assist_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        log::error!(
                            "Ошибка assist-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_research_tool(tool_name) {
            // 🔎 Исследовательские тулы (SSOT-ядро — крейт research-tools):
            // нативная замена MCP-серверов github_search/academic_search/
            // youtube_search/knowledge_api, контракт модели прежний
            // (имя/schema/формат вывода). Только сеть — VRAM-suspend не нужен.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "research" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let research_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_research_tool(tool_name, arguments, &research_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        log::error!(
                            "Ошибка research-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        // Честный текст: Usage (Input) и Io (Network) несут
                        // конкретную причину для модели — отдаём как есть.
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_youtube_tool(tool_name) {
            // 📺 Субтитры YouTube (SSOT-механика — плагин plugin-ytdlp-wrapper,
            // engine::subtitles): нативная замена MCP youtube_mcp.ts, контракт
            // модели прежний (имя/schema/формат вывода). Каталог движка и cookies
            // резолвит адаптер из конфига плагина; VRAM-suspend не нужен: HTTP +
            // yt-dlp во временный каталог, с движком LLM не конфликтуют.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "youtube" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let yt_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_youtube_tool(tool_name, arguments, &yt_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        log::error!(
                            "Ошибка youtube-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        // Честный текст (core §2.2): Usage/NotFound несут конкретную
                        // причину для модели (нет prepare, нет субтитров, yt-dlp не
                        // установлен) — отдаём текст как есть.
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_refmod_tool(tool_name) {
            // 🧩 RefMod-тулы: create (карточка из вложений юзера) / edit (warp/hue/splice
            // → новая карточка). Источники create — ТОЛЬКО вложения текущего запроса
            // (гейт §00.2: диспетчер резолвит source_image_ids → аттачменты; произвольные
            // пути диска структурно недоступны). VRAM-suspend не нужен: чистый Rust над
            // PNG-кадрами, с движком не конфликтует.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "refmod" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: Some(&self.image_artifacts),
                };
                // refmod_create читает вложения через source_image_ids (шаблон media-ветки);
                // refmod_edit работает только с карточками — вложения не нужны.
                let mut attachments = Vec::new();
                if tool_name == "refmod_create" {
                    match self
                        .request_media
                        .resolve_arguments(arguments, &*self.messages)
                    {
                        Ok(resolved) => {
                            log::info!(
                                "[REFMOD-TOOL] Resolved source_image_ids for agent '{}': resolved={}",
                                self.agent.id,
                                resolved.len()
                            );
                            attachments = resolved;
                        }
                        Err(error) => {
                            tool_output = Some(super::vram::tool_error_to_output(
                                tool_name,
                                crate::infra::ToolError::Usage(error),
                            ));
                        }
                    }
                }
                // Этап 3: голос — резолв source_audio_ids для create И edit (edit:
                // смена голоса IN-PLACE). Резолвер опционален: нет/[] → Ok(vec![]),
                // обязательность пары решает тул по своей семантике.
                let mut audio_attachments = Vec::new();
                match self
                    .request_media
                    .resolve_audio_arguments(arguments, &*self.messages)
                {
                    Ok(resolved) => {
                        if !resolved.is_empty() {
                            log::info!(
                                "[REFMOD-TOOL] Resolved source_audio_ids for agent '{}': resolved={}",
                                self.agent.id,
                                resolved.len()
                            );
                        }
                        audio_attachments = resolved;
                    }
                    Err(error) => {
                        tool_output = Some(super::vram::tool_error_to_output(
                            tool_name,
                            crate::infra::ToolError::Usage(error),
                        ));
                    }
                }
                if tool_output.is_none() {
                    match crate::infra::execute_refmod_tool(
                        tool_name,
                        arguments,
                        &code_ctx,
                        &attachments,
                        &audio_attachments,
                    ) {
                        Some(Ok(result)) => {
                            tool_output = Some(result);
                            tool_succeeded = true;
                            crate::infra::event_bus::global_bus().publish(
                                crate::infra::event_bus::AgentEvent::ToolCall {
                                    agent: self.agent.id.clone(),
                                    tool: tool_name.to_string(),
                                },
                            );
                        }
                        Some(Err(error)) => {
                            let raw_error = error.to_string();
                            log::error!(
                                "Ошибка refmod-тула '{}' (агент '{}'): {}",
                                tool_name,
                                self.agent.id,
                                raw_error
                            );
                            // Честный текст (core §2.2): Usage/NotFound/Io несут конкретную
                            // причину — маскировать «внутренней ошибкой» нельзя (иначе агент
                            // гоняет ретраи детерминированного отказа).
                            if super::vram::is_resource_error(&raw_error)
                                || super::vram::is_honest_tool_error(&error)
                            {
                                tool_output =
                                    Some(super::vram::tool_error_to_output(tool_name, error));
                            } else {
                                tool_output = Some(format!(
                                    "Ошибка '{}': внутренняя ошибка refmod-обработки",
                                    tool_name
                                ));
                            }
                        }
                        None => {
                            tool_output = Some(format!(
                                "Ошибка: Инструмент '{}' не найден.",
                                tool_name
                            ));
                        }
                    }
                }
            }
        } else if crate::infra::is_diag_tool(tool_name) {
            // 🩺 Diag-тулы (SSOT в diag-tools): snapshot (readonly) +
            // recorder start/stop («чёрный ящик», фоновый поток хоста).
            // Источники/записи только в <exe>/diag_outputs/<session_id>/ —
            // excel-гейт источников не нужен (чужих файлов diag не читает).
            // VRAM-suspend не нужен: sysinfo/PowerShell — CPU-задачи.
            tool_found = true;
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "diag" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let code_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_diag_tool(tool_name, arguments, &code_ctx) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка diag-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): Usage/NotFound/Forbidden несут
                        // конкретную причину — маскировать её «внутренней ошибкой»
                        // нельзя (иначе агент гоняет ретраи детерминированного отказа).
                        if super::vram::is_resource_error(&raw_error)
                            || super::vram::is_honest_tool_error(&error)
                        {
                            tool_output =
                                Some(super::vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка диагностики",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        }
        let mut output =
            tool_output.unwrap_or_else(|| format!("Ошибка: Инструмент '{}' не найден.", tool_name));
        // 4.5: плагин-слой — точка расширения результата инструмента (pass-through по умолчанию).
        crate::infra::plugins::global_plugins().on_tool_result(
            &self.agent.id,
            tool_name,
            &mut output,
        );
        (self.log_cb)(format!(
            "🔧 Инструмент '{}' (агент '{}') вернул результат ({} символов): {}",
            tool_name,
            self.agent.name,
            output.chars().count(),
            safe_truncate(&output, 300)
        ));
        (output, tool_found, tool_succeeded)
    }

    /// Нативный OpenAI tools[]: исполняет ВСЕ tool_calls из одного ответа модели
    /// (finish_reason="tool_calls"). История ведётся в правильном OpenAI-формате:
    /// assistant-сообщение с полем `tool_calls` + отдельные сообщения роли "tool"
    /// с tool_call_id на каждый результат. Первый успешный вызов поднимает
    /// native_used (GUARD «финал без единого тула» его отслеживает).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_native_tool_calls(
        &mut self,
        calls: &[ToolCall],
        _gen_start: Instant,
        assistant_text: &str,
    ) -> Result<DispatchCtl, String> {
        if calls.is_empty() {
            return Ok(DispatchCtl::Continue);
        }
        self.action_found = true;
        self.consecutive_incomplete = 0;
        self.thought_logged = true;

        let tool_calls_json: Vec<Value> = calls
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": c.id,
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments }
                })
            })
            .collect();

        let mut results: Vec<(String, String)> = Vec::new();
        let mut any_success = false;
        for call in calls {
            (self.status_cb)(format!("Выполнение {}...", call.name), 60);
            let args_str = call.arguments.clone();
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            (self.log_cb)(format!(
                "🔧 Агент '{}' вызвал инструмент {}: {}",
                self.agent.name,
                call.name,
                safe_truncate(&args_str, 200)
            ));
            if crate::domain::agent_manager::resolve_agent(
                self.agents,
                self.agent.folder.as_deref(),
                &call.name,
            )
            .is_ok_and(|a| a.id != self.agent.id)
            {
                (self.log_cb)(format!("⚠️ Нативный вызов: '{}' использовал tool '{}' для сабагента — это ошибка синтаксиса (нужен target).", self.agent.name, call.name));
            }
            let (output, found, succeeded) = self.run_tool_core(&call.name, &args);
            if found && succeeded {
                any_success = true;
            }
            // Ресурсная ошибка image-движка в native-пути — честный стоп сразу,
            // как в legacy-пути (ретраи бесполезны, §2.2).
            if found
                && super::vram::is_resource_error(&output)
                && (is_media_tool(&call.name) || is_mesh_tool(&call.name) || is_rig_tool(&call.name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: call.name.clone(),
                    arguments: args_str.clone(),
                    result: output.clone(),
                });
                log::error!("Ресурсная ошибка image-тула '{}' (агент '{}'): {}", call.name, self.agent.id, output);
                self.final_response =
                    super::vram::resource_error_fatal(&self.agent.id, &call.name, &output);
                return Ok(DispatchCtl::Break);
            }
            // Детерминированная сетап-ошибка (бандл не скачан / движка нет) —
            // тот же немедленный стоп, что и в legacy-пути.
            if found
                && super::vram::is_setup_error(&output)
                && (is_media_tool(&call.name) || is_mesh_tool(&call.name) || is_rig_tool(&call.name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: call.name.clone(),
                    arguments: args_str.clone(),
                    result: output.clone(),
                });
                log::error!("Сетап-ошибка media-тула '{}' (агент '{}'): {}", call.name, self.agent.id, output);
                self.final_response = super::vram::setup_error_fatal(&output);
                return Ok(DispatchCtl::Break);
            }
            self.tool_calls.push(ToolCallInfo {
                tool_name: call.name.clone(),
                arguments: args_str.clone(),
                result: output.clone(),
            });
            // Большие результаты — в spill-файл, модели отдаём конденсированное содержание.
            let (model_output, _spilled) = spill_if_large(&output, &self.agent.id, self.spill_idx);
            self.spill_idx += 1;
            results.push((call.id.clone(), model_output));

            if self.depth == 0 {
                let stored = safe_truncate(&output, THOUGHT_STORE_MAX_CHARS);
                self.messages.push(ChatMessage {
                    id: Some(format!("msg_{}", self.msg_counter)),
                    msg_type: "thought".to_string(),
                    content: format!(
                        "🔧 Вызван инструмент {}: {}\nРезультат: {}",
                        call.name,
                        safe_truncate(&args_str, 200),
                        stored
                    ),
                    sub_calls: None,
                    author: Some(self.agent.id.clone()),
                    model: Some(extract_model_filename(self.engine.model_path())),
                    time_sec: None,
                    attachments: None,
                    phase: None,
                    author_name: Some(self.agent.name.clone()),
                });
                *self.msg_counter += 1;
            }
        }

        self.consecutive_failed_tools = if any_success {
            0
        } else {
            self.consecutive_failed_tools + 1
        };
        if self.consecutive_failed_tools >= 3 {
            self.final_response = format!(
                "{} Лимит неудачных вызовов инструмента ({}). Агент: '{}'. Невозможно продолжить.",
                AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id
            );
            return Ok(DispatchCtl::Break);
        }
        if any_success {
            self.native_used = true;
        }

        // OpenAI-формат: assistant-сообщение с tool_calls + результаты роли "tool".
        // Текст боком с вызовом сохраняем в content (пустой → null в сериализации).
        let assistant_msg = LlmMessage {
            role: "assistant".to_string(),
            content: assistant_text.to_string(),
            ..Default::default()
        }
        .with_tool_calls(tool_calls_json);
        self.llm_messages.push(assistant_msg);
        for (id, content) in results {
            self.llm_messages
                .push(LlmMessage::default().as_tool_result(id, content));
        }
        self.continuation_raw.clear();
        self.continuation_mark = None;
        Ok(DispatchCtl::Continue)
    }

    /// Блок вызова сабагента / обработки невалидного `target`.
    ///
    /// Рекурсивно вызывает `run_agent_node` для найденного сабагента и
    /// сохраняет отчёт; при невалидном target инкрементирует счётчик и
    /// подмешивает корректирующее сообщение. Возвращает `DispatchCtl`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_subagent_call(
        &mut self,
        parsed: &ParsedOrchestratorResponse,
        gen_start: Instant,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
        max_gen_tokens: usize,
    ) -> Result<DispatchCtl, String> {
        // Деструктуризация на непересекающиеся поля: снимает конфликт
        // «&mut self + передача &mut messages в рекурсивный run_agent_node».
        let RunContext {
            engine,
            agent,
            agents,
            messages,
            msg_counter,
            all_sub_calls,
            llm_messages,
            final_response,
            consecutive_invalid_targets,
            thought_logged,
            log_cb,
            status_cb,
            subcall_cb,
            stream_meta,
            prompt_log,
            bins_dir,
            grammars_dir,
            model_params,
            format_type,
            cancel_flag,
            depth,
            has_tools_for_prompt,
            all_tools,
            continuation_raw,
            continuation_mark,
            session_id,
            workspace_root,
            write_root,
            request_media,
            image_artifacts,
            write_outside,
            agent_grammar: _,
            active_grammar: _,
            ..
        } = self;

        // Резолв сабагента в команде ВЫЗЫВАЮЩЕГО: `frontend/shadow_worker` и
        // `planner` — локальные ссылки. Строгая ошибка вместо `.find()`:
        // неудачный резолв уходит в ветку «невалидный target» с фидбэком модели.
        let resolved_subagent = crate::domain::agent_manager::resolve_agent(
            agents,
            (*agent).folder.as_deref(),
            &parsed.target,
        );
        if let Ok(subagent) = resolved_subagent {
            *consecutive_invalid_targets = 0;
            log_agent_thought(
                &*log_cb,
                *agent,
                "вызов",
                &parsed.target,
                &parsed.thought,
                gen_start.elapsed().as_secs_f32(),
                *depth,
            );
            *thought_logged = true;

            (*log_cb)(format!(
                "📞 {} вызывает сабагента: {}",
                (*agent).name,
                subagent.name
            ));

            let start_len = (**all_sub_calls).len();
            let mut sub_pending_signal = None;
            let sub_result = run_agent_node(
                (*log_cb).clone(),
                (*status_cb).clone(),
                (*subcall_cb).clone(),
                *engine,
                subagent,
                *agents,
                parsed.content.clone(),
                vec![],
                request_media.clone(),
                image_artifacts.clone(),
                max_gen_tokens,
                *model_params,
                *format_type,
                cancel_flag.clone(),
                *depth + 1,
                &mut **all_sub_calls,
                Some((*agent).name.clone()),
                *bins_dir,
                *grammars_dir,
                &mut **messages,
                &mut **msg_counter,
                String::new(),
                None,
                stream_meta.clone(),
                false,
                prompt_log.clone(),
                session_id.clone(),
                workspace_root.clone(),
                write_root.clone(),
                *write_outside,
                &mut sub_pending_signal,
            )?;
            let end_len = (**all_sub_calls).len();
            let node_sub_calls = if start_len < end_len {
                Some((**all_sub_calls)[start_len..end_len].to_vec())
            } else {
                None
            };

            if sub_result.starts_with(AGENT_ERROR_PREFIX) {
                (*log_cb)(format!(
                    "❌ Сабагент '{}' вернул ошибку — fold: {}",
                    subagent.id, sub_result
                ));
                let err_msg = ChatMessage {
                    id: Some(format!("msg_{}", **msg_counter)),
                    msg_type: "thought".to_string(),
                    content: sub_result.clone(),
                    sub_calls: node_sub_calls.clone(),
                    author: Some(subagent.id.clone()),
                    model: Some(extract_model_filename((*engine).model_path())),
                    time_sec: None,
                    attachments: None,
                    phase: Some(2),
                    author_name: Some(subagent.name.clone()),
                };
                push_report(&mut **messages, err_msg);
                **msg_counter += 1;
                *final_response = sub_result;
                return Ok(DispatchCtl::Break);
            }

            let msg = ChatMessage {
                id: Some(format!("msg_{}", **msg_counter)),
                msg_type: "thought".to_string(),
                content: sub_result.clone(),
                sub_calls: node_sub_calls.clone(),
                author: Some(subagent.id.clone()),
                model: Some(extract_model_filename((*engine).model_path())),
                time_sec: None,
                attachments: None,
                phase: Some(2),
                author_name: Some(subagent.name.clone()),
            };
            push_report(&mut **messages, msg);
            **msg_counter += 1;
            // Сигнал сабагента сохраняется ПОСЛЕ thought.
            if let Some(signal) = sub_pending_signal.take() {
                push_report(&mut **messages, signal);
                **msg_counter += 1;
            }

            let is_cloud = self.engine.is_cloud();
            let new_sys = build_system_prompt(
                *agent,
                &**messages,
                *has_tools_for_prompt,
                all_tools,
                max_gen_tokens,
                self.signal_contract.as_ref(),
                self.native_tools.is_some(),
                self.hybrid_gbnf.is_some(),
                is_cloud,
            );
            if let Some(f) = llm_messages.first_mut() {
                if f.role == "system" {
                    f.content = new_sys;
                }
            }
            llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.to_string()
                } else {
                    raw_response.to_string()
                },
                ..Default::default()
            });
            continuation_raw.clear();
            *continuation_mark = None;
            llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: format!(
                    "Отчет от {}:\n{}\n\nЕсли достаточно — ответь ОБЫЧНЫМ ТЕКСТОМ.",
                    subagent.name,
                    truncate_result(&sub_result, 2000)
                ),
                ..Default::default()
            });
            Ok(DispatchCtl::Continue)
        } else {
            *consecutive_invalid_targets += 1;
            if *consecutive_invalid_targets >= 3 {
                (*log_cb)(format!(
                    "❌ {} превысил лимит неверных target-вызовов (3).",
                    (*agent).name
                ));
                *final_response = format!(
                    "{} Агент '{}' вызывает несуществующего сабагента '{}'. Невозможно продолжить.",
                    AGENT_ERROR_PREFIX,
                    (*agent).id,
                    parsed.target
                );
                return Ok(DispatchCtl::Break);
            }
            llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.to_string()
                } else {
                    raw_response.to_string()
                },
                ..Default::default()
            });
            continuation_raw.clear();
            *continuation_mark = None;
            let valid_ids = valid_agent_ids(*agents, &(*agent).id, "primary");
            let error_msg = if valid_ids.is_empty() {
                format!("Ошибка: Агент '{}' не найден.", parsed.target)
            } else {
                format!("Ошибка: Агент '{}' не найден. Доступные агенты: {}. Ответь JSON с одним из них.", parsed.target, valid_ids.join(", "))
            };
            llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: error_msg,
                ..Default::default()
            });
            Ok(DispatchCtl::Continue)
        }
    }

    /// Обработка emit_signal — вынесена из execute_tool_call для переиспользования
    /// в Phase 2 (JSON-only fallback). Возвращает Break (сигнал сохранён) или
    /// Continue (ошибка — модель должна исправить конверт).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_emit_signal(
        &mut self,
        arguments: &Value,
        thought: &str,
        gen_start: Instant,
        raw_response: &str,
        combined: &str,
        parse_target: &str,
        _response: &str,
        json_only_rescue: bool,
        is_continuation: bool,
    ) -> Result<DispatchCtl, String> {
        let mut key_val = arguments.get("key");
        let mut val_val = arguments.get("value");
        if key_val.is_none() && val_val.is_none() {
            if let Some(props) = arguments.get("properties") {
                key_val = props.get("key");
                val_val = props.get("value");
            }
        }
        let key = key_val.and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        let value = val_val.filter(|v| !v.is_null());

        if let (Some(key), Some(value)) = (key, value) {
            // Нормализация вердикт-union полей (06.11.2026, инцидент
            // маршрутизации): строка «false (пояснение)» — склеенная форма
            // отказа вместо литерала `false`; канонизируется ДО валидации
            // и сохранения. Единая точка всех путей сигнала (слоты, конверт,
            // облако): в messages[] форма `string|false` однозначна (§00.2).
            let normalized = self
                .signal_contract
                .as_ref()
                .map(|c| normalize_signal_value(&c.value_schema, value))
                .unwrap_or_else(|| value.clone());
            let value = &normalized;
            // ЧЕСТНАЯ валидация формы сигнала против контракта (SSOT).
            if let Some(contract) = &self.signal_contract {
                // Проверка ключа (ТЗ спеца, Задача 2): чужой key — ошибка
                // тула тем же путём, что валидационная (кап + фидбек с
                // правильным contract.key).
                let validation_result = if key != contract.key {
                    Err(format!(
                        "Ошибка: emit_signal вызван с ключом '{}', но контракт агента требует ключ '{}'. Исправь и вызови СНОВА.",
                        key, contract.key
                    ))
                } else {
                    validate_signal_value(contract, value)
                };
                if let Err(e) = validation_result {
                    self.consecutive_failed_tools += 1;
                    (self.log_cb)(format!("⚠️ emit_signal: '{}' валидация: {}", key, e));
                    if self.consecutive_failed_tools >= 3 {
                        // §00.2: бесконечный цикл перегенераций структурно
                        // исключён — жёсткий кап, как у обычных тулов (3
                        // неудачи подряд → честный стоп). Инцидент 03.11.2026:
                        // ветка инкрементировала счётчик, но нигде не
                        // проверяла — валидатор молотил 16+ попыток по ~26 с.
                        self.final_response = format!(
                            "{} Лимит неудачных попыток сигнала ({}). Агент: '{}'. Сигнал: '{}'. Невозможно продолжить.",
                            AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id, key
                        );
                        return Ok(DispatchCtl::Break);
                    }
                    // Ошибка обязана дойти до эмиттера: без фидбека ретрай
                    // слепой (модель не видит причину и перегенерирует то же
                    // самое — вторая половина инцидента 03.11.2026).
                    self.tool_calls.push(ToolCallInfo {
                        tool_name: "emit_signal".to_string(),
                        arguments: arguments.to_string(),
                        result: e.clone(),
                    });
                    self.llm_messages.push(LlmMessage {
                        role: "assistant".to_string(),
                        content: if is_continuation {
                            combined.to_string()
                        } else {
                            raw_response.to_string()
                        },
                        ..Default::default()
                    });
                    self.continuation_raw.clear();
                    self.continuation_mark = None;
                    // Слот-осведомлённый фидбек (ТЗ спеца, Задача 2): слотовый
                    // контракт emit_signal не вызывает — противоречие с его
                    // системным промптом устранено.
                    let feedback = if is_slot_verdict_contract(&contract.value_schema) {
                        "⚠️ Сигнал не сохранён. Исправь указанную ошибку и повтори ответ в строгом слотовом формате (инструмент emit_signal вызывать НЕ нужно).".to_string()
                    } else {
                        "⚠️ Сигнал не сохранён. Исправь value и вызови emit_signal СНОВА со всеми обязательными полями контракта.".to_string()
                    };
                    self.llm_messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: format!(
                            "[РЕЗУЛЬТАТ ИНСТРУМЕНТА emit_signal]:\n{}\n\n{}",
                            e, feedback
                        ),
                        ..Default::default()
                    });
                    return Ok(DispatchCtl::Continue);
                }
            }
            self.consecutive_failed_tools = 0;
            self.signal_saved = true;
            // Сигнал сохраняется КАК ВЫДАН: никакой агент-специфичной механики в
            // общем emit-пути нет (движок агент-агностичен). Доменные вычисления
            // над сигналом (напр. pattern_vector валидатора) — ноды custom_tool_call
            // в графе команды (compute_pattern → ../tools/compute_pattern_type.ts).
            let signal_content = serde_json::json!({key: normalized}).to_string();
            let signal_msg = ChatMessage {
                id: Some(format!("msg_{}", self.msg_counter)),
                msg_type: "signal".to_string(),
                content: signal_content.clone(),
                sub_calls: None,
                author: Some(self.agent.id.clone()),
                model: None,
                time_sec: None,
                attachments: None,
                phase: Some(2),
                author_name: Some(self.agent.name.clone()),
            };
            self.pending_signal = Some(signal_msg);
            *self.msg_counter += 1;
            (self.log_cb)(format!(
                "📡 emit_signal: '{}' = {} (в messages[], signal bus подхватит после узла)",
                key,
                safe_truncate(&signal_content, 200)
            ));

            // Результат (анализ) агента в messages[] сохраняет вызывающий.
            let (analysis, _) = strip_tool_call(parse_target);
            let analysis = if analysis.trim().is_empty() {
                let think_contents = extract_think_content(raw_response);
                if !think_contents.is_empty() {
                    think_contents.join("\n\n")
                } else if thought.is_empty() {
                    // Конверт сигнала больше не несёт поле thought (двухфазный режим:
                    // размышления агента уже сохранены как отдельное thought-сообщение
                    // в Phase 1). Не подставляем сюда сырой JSON-конверт — иначе он
                    // попадёт в сообщение агента в GUI.
                    String::new()
                } else {
                    thought.to_string()
                }
            } else {
                analysis
            };

            // Слот отчёта обязан существовать (draft_count_for_contract ≥ 1),
            // поэтому пустой анализ при валидном сигнале в ОСНОВНОМ вызове —
            // аномалия: модель выдала пустой черновик либо путь извлечения сломан.
            // Phase-2 JSON-only rescue исключён: там отчёт не нужен (мысли
            // Phase 1 уже сохранены отдельным thought-сообщением). Диагностика,
            // не маскировка: сигнал сохраняется как обычно.
            if analysis.trim().is_empty() && !json_only_rescue {
                log::warn!(
                    "emit_signal: пустой отчёт при валидном сигнале '{}' (агент '{}', depth={})",
                    key,
                    self.agent.id,
                    self.depth
                );
            }
            (self.log_cb)(format!(
                "💭 Мысль {} [d={}] (сигнал + анализ) [⏱{:.1}с]: {}",
                self.agent.name,
                self.depth,
                gen_start.elapsed().as_secs_f32(),
                safe_truncate(&analysis, 500)
            ));
            self.tool_calls.push(ToolCallInfo {
                tool_name: "emit_signal".to_string(),
                arguments: arguments.to_string(),
                result: format!("✅ Сигнал '{}' сохранён", key),
            });
            self.final_response = if self.signal_analysis.is_empty() {
                analysis
            } else {
                self.signal_analysis.clone()
            };
            return Ok(DispatchCtl::Break);
        } else {
            let key_str = arguments
                .get("key")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "отсутствует".to_string());
            let val_str = arguments
                .get("value")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "отсутствует".to_string());
            (self.log_cb)(format!("❌ emit_signal: невалидный конверт (key={}, value={}). Требуется {{\"key\":\"...\",\"value\":...}}", key_str, val_str));
            self.consecutive_failed_tools += 1;
            // Симметричный кап (ТЗ спеца, Задача 2): ветка невалидного
            // конверта раньше инкрементировала счётчик без проверки —
            // бесконечный цикл перегенераций.
            if self.consecutive_failed_tools >= 3 {
                self.final_response = format!(
                    "{} Лимит неудачных попыток сигнала ({}). Агент: '{}'. Невозможно продолжить.",
                    AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id
                );
                return Ok(DispatchCtl::Break);
            }
            self.tool_calls.push(ToolCallInfo {
                tool_name: "emit_signal".to_string(),
                arguments: arguments.to_string(),
                result: format!("❌ Невалидный конверт: key={}, value={}", key_str, val_str),
            });
            self.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if combined.is_empty() {
                    raw_response.to_string()
                } else {
                    combined.to_string()
                },
                ..Default::default()
            });
            self.continuation_raw.clear();
            self.continuation_mark = None;
            self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!(
                "Ошибка: emit_signal требует 'key' (строка) и 'value' (объект). Получено: key={}, value={}. Исправь и вызови СНОВА.",
                key_str, val_str
            ) , ..Default::default()});
            return Ok(DispatchCtl::Continue);
        }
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

    /// Слотовый контракт: guard-подсказка — тот же SSOT-слотовый блок, что в
    /// попытке 1, и НЕ требует emit_signal (промпт попытки 1 сам говорит
    /// «вызывать НЕ нужно» — противоречие guard↔промпт устранено, 09.11.2026).
    #[test]
    fn signal_retry_texts_slot_mode_matches_prompt_and_never_demands_emit_signal() {
        let contract = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "e1": { "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 200 }, { "const": false }] },
                    "target": { "type": "string", "minLength": 1, "maxLength": 160 }
                },
                "required": ["e1", "target"]
            }),
        };
        let (marker, hint) = signal_retry_texts(&contract, 1);
        assert!(marker.contains("СИГНАЛ НЕ СОБРАН"), "{marker}");
        assert!(marker.contains("validator_report"), "{marker}");
        assert!(
            !marker.contains("emit_signal"),
            "слотовый маркер не должен звать emit_signal: {marker}"
        );
        assert!(hint.contains("Element 1: "), "подсказка обязана нести слотовый SSOT-блок: {hint}");
        assert!(hint.contains("Target: "), "финальные слоты тоже в блоке: {hint}");
        assert!(
            hint.contains("вызывать НЕ нужно"),
            "подсказка обязана совпадать с промптом попытки 1: {hint}"
        );
    }

    /// Конвертный контракт: прежние тексты дословно (регрессия формулировок
    /// запрещена — юзер и модель привыкали к «СИГНАЛ НЕ ДОСТАВЛЕН»).
    #[test]
    fn signal_retry_texts_envelope_mode_preserves_legacy_wording() {
        let contract = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({ "type": "string", "enum": ["Конкретная проблема", "Кластер"] }),
        };
        let (marker, hint) = signal_retry_texts(&contract, 2);
        assert_eq!(
            marker,
            "⚠️ СИГНАЛ НЕ ДОСТАВЛЕН (попытка 2): ответ модели не содержал обязательного вызова emit_signal (\"focus_keeper\") — вердикт не получен. Ответ возвращён модели на доработку."
        );
        assert!(
            hint.contains("Выдай ВЕСЬ результат ТОЛЬКО вызовом emit_signal"),
            "{hint}"
        );
        assert!(
            hint.contains("{\"tool\": \"emit_signal\", \"arguments\": {\"key\": \"focus_keeper\""),
            "{hint}"
        );
    }

    /// Санитизация тела мысли (ТЗ спеца, Задача 4): литералы тегов удаляются,
    /// текст ПОСЛЕ вложенного `<think>` сохраняется (кириллическая «т» в
    /// «Elemenт» из сессии 1797240596280 не маскирует фидбэк).
    #[test]
    fn sanitize_thought_body_strips_tags_but_keeps_following_text() {
        let cleaned = sanitize_thought_body("мысль 1\nElemenт 4: <think>\nмысль 2");
        assert!(!cleaned.contains("<think>"), "тег обязан удалиться: {cleaned}");
        assert!(cleaned.contains("мысль 2"), "текст после тега обязан сохраниться: {cleaned}");
        assert!(cleaned.contains("Elemenт 4:"), "контекст вокруг тега обязан сохраниться: {cleaned}");
        // Канальные маркеры и схлопывание пустых строк.
        let cleaned2 = sanitize_thought_body("<|channel>мысль\n\n\n\nконец<|turn>");
        assert!(!cleaned2.contains("<|channel>") && !cleaned2.contains("<|turn>"), "{cleaned2}");
        assert!(cleaned2.contains("конец"), "{cleaned2}");
        assert!(!cleaned2.contains("\n\n\n"), "тройные переносы обязаны схлопнуться: {cleaned2:?}");
    }
}
