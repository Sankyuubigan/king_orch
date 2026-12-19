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

// ── Прогон агента (декомпозиция 17.12.2026): `run_chat` и `run_agent_node`
// разложены по шагам в `agent_run/`; дверь модуля сохраняет прежние пути.
pub(crate) mod agent_run;
pub use agent_run::prompt_worst::build_worst_agent_prompt;
pub use agent_run::run_chat::run_chat;
pub(crate) use agent_run::*;

use crate::domain::agent_manager::{load_agents, AgentProfile};
use crate::domain::parsers::{
    clean_thought_tags, extract_think_content, extract_thought_from_partial_json,
    has_incomplete_json_action, is_thinking_truncated,
    looks_like_broken_tool_call, needs_cutoff_continuation, parse_orchestrator_response,
    parse_tool_call, parse_tool_call_detailed, split_thinking_and_answer, ToolCallParse,
};
use crate::domain::signals::{
    assemble_slot_signal_value, assemble_slot_signal_value_diag,
    build_signal_envelope_grammar_with_think_budget, build_signal_envelope_json_only_grammar,
    contract_envelope_tokens, draft_count_for_contract, has_slot_verdict_plan, slot_anchor_labels,
    load_signal_contract, think_slot_count, SignalContract,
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
