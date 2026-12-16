//! Дверь модуля компакции контекста LLM + общие helper-ы слоёв.
//!
//! Раскладка (декомпозиция god-файла 17.12.2026 — ЧИСТЫЙ перенос кода:
//! поведение, публичный API, тексты логов/ошибок и видимости сохранены как были):
//! - `summarize` — `CompactionReport` и `compact_llm_messages`;
//! - `truncate` — `last_real_user_idx` и `truncate_largest`;
//! - `classify` — детекторы класса ошибки (переполнение/сервер/таймаут);
//! - `tests` — тесты (перенесены как есть).

use crate::infra::LlmMessage;

mod classify;
mod summarize;
mod truncate;
#[cfg(test)]
mod tests;

pub(crate) use classify::{is_context_overflow, is_server_unavailable, is_stream_timeout};
pub(crate) use summarize::{compact_llm_messages, CompactionReport};
pub(crate) use truncate::{last_real_user_idx, truncate_largest};

/// Голова + хвост по codepoint-символам (Rust `char` = scalar value, surrogate-pair целы;
/// графемные кластеры могут разорваться — только косметика). Если текст короче 2·keep —
/// возвращает его целиком без хвоста.
fn head_tail(s: &str, keep: usize) -> (String, String) {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= keep * 2 {
        return (s.to_string(), String::new());
    }
    let head: String = chars.iter().take(keep).collect();
    let tail: String = chars.iter().rev().take(keep).rev().collect();
    (head, tail)
}

/// Усечь (head/tail) старые сообщения диапазона `[start..end)`, не удаляя их
/// из промпта (start — защищённая голова: system + pinned).
fn truncate_range(
    messages: &mut Vec<LlmMessage>,
    start: usize,
    end: usize,
    report: &mut CompactionReport,
) {
    for m in messages.iter_mut().take(end).skip(start) {
        let len = m.content.chars().count();
        if len > 800 {
            let (head, tail) = head_tail(m.content.as_str(), 400);
            let dropped = len - head.chars().count() - tail.chars().count();
            m.content = format!("{} …[свёрнуто {} симв]… {}", head, dropped, tail);
            report.history_truncated += 1;
        }
    }
    report.history_compressed = true;
}
