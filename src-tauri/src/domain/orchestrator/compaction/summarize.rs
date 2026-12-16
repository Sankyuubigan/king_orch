//! LLM-саммари диапазона истории и отчёт компакции (слои 1-2).
//!
//! Перенесено из `compaction.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::*;
use crate::infra::LlmMessage;

/// Единый pipeline компакции контекста перед генерацией. Работает ТОЛЬКО с
/// не-system сообщениями (system-промпт сохраняется целиком). Стратегии по
/// возрастанию агрессивности (по паттернам deepseek-harness `compaction.md`):
///   0) бюджет считается в РЕАЛЬНЫХ ТОКЕНАХ (через `token_count`), а не в символах;
///   1) сворачиваем крупные (ещё не spilled) результаты инструментов в head/tail
///      (голова+хвост), теряя только середину — как `ctx.toolResultPruner`;
///   2) сжимаем самые старые сообщения в ОДИН связный LLM-саммари (`summarize`),
///      заменяя диапазон узлом `[СЖАТАЯ ИСТОРИЯ]` (а не тупыми эксцерптами);
///   3) если суммаризовать нельзя/не вышло (диапазон мал или LLM упал) —
///      усекаем старые сообщения head/tail (truncate, не delete): сохраняем сигнал;
///   4) абсолютный last-resort — жёстко дропаем старейшие, пока не влезем
///      (только если ничего другого не помогло; узел саммари не трогаем).
/// Отчёт — чтобы вызывающий ОБЯЗАТЕЛЬНО записал в лог, что из контекста удалено
/// (правило: тихих операций с данными нет).
pub(crate) struct CompactionReport {
    pub tool_results_pruned: usize,
    /// История была изменена (саммари или усечение) — для лога/телеметрии.
    pub history_compressed: bool,
    /// История сжата через LLM-саммари (а не просто усечена).
    pub history_summarized: bool,
    /// Число исторических сообщений, усечённых head/tail (слой 3).
    pub history_truncated: usize,
    /// Сколько старых сообщений ушло из промпта (слой 2 replace-счётчик + слой 4 drop).
    pub old_messages_dropped: usize,
}

/// `token_count(msgs)` — реальный подсчёт токенов промпта (в проде — `engine.get_tokens_count`).
/// `summarize(text)` — LLM-саммаризация диапазона; `None` = не удалось/неприменимо.
/// Оба — замыкания, чтобы модуль оставался тестируемым без запущенного llama-server.
pub(crate) fn compact_llm_messages<L, F, G>(
    messages: &mut Vec<LlmMessage>,
    budget_tokens: usize,
    keep_recent: usize,
    token_count: F,
    summarize: G,
    log_cb: L,
) -> CompactionReport
where
    L: Fn(String),
    F: Fn(&[LlmMessage]) -> usize,
    G: Fn(&str) -> Option<String>,
{
    let mut report = CompactionReport {
        tool_results_pruned: 0,
        history_compressed: false,
        history_summarized: false,
        history_truncated: 0,
        old_messages_dropped: 0,
    };
    if messages.len() <= 1 {
        return report;
    }

    let total = |msgs: &[LlmMessage]| token_count(msgs);
    if total(messages) <= budget_tokens {
        return report;
    }

    // Защищённая голова (спец 21.11.2026, 07-ответ.md): system (idx 0) +
    // закреплённые (pinned) сообщения сразу после него — фрейм агента /
    // persona. Все слои компакции работают только с хвостом после этой
    // головы: срез фрейма = «агент не видит ни одного сообщения юзера и
    // собственного фрейма» (ход 09:53 21.11.2026).
    let protected_head = 1 + messages[1..].iter().take_while(|m| m.is_pinned()).count();

    // Слой 1: head/tail pruning крупных результатов инструментов.
    for m in messages.iter_mut().skip(protected_head) {
        if m.content.contains("[РЕЗУЛЬТАТ ИНСТРУМЕНТА")
            && !m.content.contains("сохранён в файл spills")
            && !m.content.contains("свёрнуто")
            && m.content.chars().count() > 1500
        {
            let tool = m
                .content
                .lines()
                .next()
                .map(|l| {
                    l.trim_start_matches("[РЕЗУЛЬТАТ ИНСТРУМЕНТА ")
                        .trim_end_matches("]:")
                        .trim()
                        .to_string()
                })
                .unwrap_or_else(|| "инструмент".to_string());
            let (head, tail) = head_tail(m.content.as_str(), 400);
            let dropped = m.content.chars().count() - head.chars().count() - tail.chars().count();
            m.content = format!(
                "[РЕЗУЛЬТАТ ИНСТРУМЕНТА {}] …[свёрнуто {} симв: оставлены голова+хвост]…\n{}\n…\n{}",
                tool, dropped, head, tail
            );
            report.tool_results_pruned += 1;
        }
    }
    if total(messages) <= budget_tokens {
        return report;
    }

    // Слои 2/3: старые сообщения (кроме защищённой головы + `keep_recent`
    // последних).
    let n = messages.len();
    let keep_recent = keep_recent.max(2);
    if n > keep_recent + protected_head {
        let mut compress_end = n - keep_recent; // эксклюзивно
                                                // Защита пары: если сохраняемый messages[compress_end] — результат
                                                // инструмента, а его вызов (assistant, в dropped) удалён — дропаем и его,
                                                // чтобы не оставлять висящий результат без пары.
        if compress_end < n
            && messages[compress_end]
                .content
                .contains("[РЕЗУЛЬТАТ ИНСТРУМЕНТА")
            && messages[compress_end - 1].role == "assistant"
        {
            compress_end += 1;
        }
        let range_count = compress_end - protected_head; // сколько старых сообщений в диапазоне
        if range_count >= 6 {
            // Слой 2: LLM-саммари затенённого диапазона.
            let mut to_summarize = String::new();
            for m in messages.iter().take(compress_end).skip(protected_head) {
                to_summarize.push_str(&format!("({}) {}\n\n", m.role, m.content));
            }
            match summarize(&to_summarize) {
                Some(summary) => {
                    messages.drain(protected_head..compress_end);
                    messages.insert(
                        protected_head,
                        LlmMessage {
                            role: "system".to_string(),
                            content: format!("[СЖАТАЯ ИСТОРИЯ]: {}", summary),
                            ..Default::default()
                        },
                    );
                    report.old_messages_dropped += range_count;
                    report.history_compressed = true;
                    report.history_summarized = true;
                }
                None => {
                    log_cb(
                        "⚠️ Саммаризация истории не удалась — переходим к усечению (head/tail)."
                            .into(),
                    );
                    truncate_range(messages, protected_head, compress_end, &mut report);
                }
            }
        } else {
            // Слой 3: диапазон мал — сразу усечение (head/tail), суммаризация не окупается.
            truncate_range(messages, protected_head, compress_end, &mut report);
        }
    }
    if total(messages) <= budget_tokens {
        return report;
    }

    // Слой 4: абсолютный last-resort — жёстко дропаем старейшие, пока не
    // влезем. Не трогаем: закреплённые (pinned — фрейм агента), узел
    // `[СЖАТАЯ ИСТОРИЯ]` (продукт сжатия, не сырьё), task текущего прогона
    // (последний элемент) и последнюю РЕАЛЬНУЮ реплику пользователя (спец
    // 21.11.2026, 07-ответ.md, инвариант (d): в графе последний user —
    // заглушка «Выполни задачу.», текст юзера — раньше в истории). Удалять
    // нечего → break: дальше честный отказ вызывающего вместо тихой потери
    // инвариантов.
    while messages.len() > 2 {
        if total(messages) <= budget_tokens {
            break;
        }
        let last_user = last_real_user_idx(messages);
        let idx = (protected_head..messages.len().saturating_sub(1)).find(|&i| {
            let m = &messages[i];
            !m.is_pinned() && !m.content.contains("[СЖАТАЯ ИСТОРИЯ]") && Some(i) != last_user
        });
        match idx {
            Some(i) => {
                messages.remove(i);
                report.old_messages_dropped += 1;
            }
            None => break,
        }
    }
    if report.old_messages_dropped > 0 || report.history_truncated > 0 {
        report.history_compressed = true;
    }
    report
}
