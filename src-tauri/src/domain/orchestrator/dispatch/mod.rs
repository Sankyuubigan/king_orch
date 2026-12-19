//! Дверь модуля диспетчеризации оркестратора: `RunContext` (разделяемое
//! состояние цикла `run_agent_node`), `DispatchCtl` и реэкспорты подмодулей.
//!
//! Раскладка (декомпозиция god-файла 17.12.2026 — ЧИСТЫЙ перенос кода:
//! поведение, публичный API, порядок веток, тексты логов/ошибок не менялись):
//! - `guard` — GUARD «финал без действия» (вердикты, ретраи, честные ошибки);
//! - `signals` — сигнальный контур (fallback-экстракция, `emit_signal`);
//! - `tool_call` — исполнение tool-вызовов (legacy-конверт и native `tools[]`);
//! - `subagent` — вызов сабагента / невалидный `target`;
//! - `tools` — ядро `run_tool_core` и группы инструментов по capability.

use super::*;
use crate::infra::*; // LlmEngine, ChatMessage, LlmMessage, SubCall, ToolCallInfo, ModelParams, GrammarSpec, extract_model_filename, push_report
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::{atomic::AtomicBool, Arc};

mod guard;
mod signals;
mod subagent;
mod tool_call;
mod tools;

pub(crate) use guard::FinalGuardVerdict;
use tools::sanitize_thought_body;

/// Управляющий сигнал цикла `run_agent_node`: как продолжить после
/// вызова `execute_tool_call` / `handle_subagent_call`.
pub(crate) enum DispatchCtl {
    /// Продолжить цикл со следующей итерацией (бывший `continue`).
    Continue,
    /// Прервать цикл и вернуть `ctx.final_response` (бывший `break`).
    Break,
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
    ///
    /// `force_no_thinking` — состояние ретрай-обёртки «думатель без ответа».
    /// У signal-агента гибридный конверт с think-блоком в этом состоянии
    /// разрешает ровно ту петлю, которую ретрай лечит: модель, игнорирующая
    /// `enable_thinking=false` (Ornith-класс), получает грамматический think и
    /// сжигает бюджет на повторные черновики вместо конверта (сессия
    /// 1797580660263, msg_16: 7 блоков «Готово!» при потолке 3000 символов).
    /// Поэтому при `force_no_thinking` signal-агент идёт по JSON-only конверту
    /// (тот же билдер, что у Phase 2): think структурно невозможен.
    pub(crate) fn restore_grammar(&self, force_no_thinking: bool) {
        if force_no_thinking {
            if let Some(contract) = &self.signal_contract {
                self.engine.set_grammar(Some(GrammarSpec {
                    gbnf: Some(build_signal_envelope_json_only_grammar(contract)),
                    json_schema: None,
                }));
                return;
            }
        }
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
}
