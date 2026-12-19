//! Прогон агента: `run_chat` (точка входа хода) и `run_agent_node` (цикл
//! LLM-вызовов с тулами/сигналами/докачками), разложенные по шагам.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

pub(crate) mod dispatch_steps;
pub(crate) mod finish;
pub(crate) mod generate;
pub(crate) mod generation;
#[path = "loop.rs"]
pub(crate) mod agent_loop;
pub(crate) mod overflow;
pub(crate) mod prologue;
pub(crate) mod prompt_build;
pub(crate) mod prompt_worst;
pub(crate) mod retries;
pub(crate) mod run_chat;
pub(crate) mod run_chat_prep;
pub(crate) mod setup;
pub(crate) mod step_macros;
pub(crate) mod thoughts;
pub(crate) mod verdicts;

pub(crate) use agent_loop::run_agent_node;
// Часть имён ниже в lib-сборке выглядит «неиспользуемой»: их зовут только тесты
// (`use super::*;` из области модуля), сам код идёт полным путём через подмодуль.
// Проверено прогоном №4 (17.12.2026): удаление такого реэкспорта валит ТЕСТ-сборку
// (`E0432: unresolved import`) при зелёной lib-сборке. Реэкспорт обязателен —
// гасим заведомо ложный сигнал, чтобы его не «прибрали» повторно.
#[allow(unused_imports)]
pub(crate) use generation::{
    cutoff_continuation_conditions, has_json_thought_without_action, push_continuation_for_cutoff,
};
#[allow(unused_imports)]
pub(crate) use prompt_worst::{build_worst_agent_prompt, mmproj_resolve_needed, spill_root_dir};
#[allow(unused_imports)]
pub(crate) use run_chat::run_chat;
#[allow(unused_imports)]
pub(crate) use verdicts::{
    is_agent_error, reasoning_truncated_verdict, resolve_disable_reasoning,
    resolve_enforce_tool_choice, should_push_think_bodies, signal_think_truncation_decision,
    signal_think_truncation_error, ReasoningTruncatedVerdict,
};

#[cfg(test)]
mod tests;
