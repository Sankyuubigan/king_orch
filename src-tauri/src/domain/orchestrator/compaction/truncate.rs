//! Текстовое усечение head/tail: индекс последней реальной реплики юзера и
//! усечение самого крупного сообщения (слои 3-4).
//!
//! Перенесено из `compaction.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::*;
use crate::infra::LlmMessage;

/// Индекс последней «настоящей» реплики пользователя — user-сообщения, НЕ
/// являющегося последним элементом массива (последний элемент — task текущего
/// прогона; в графе это может быть заглушка «Выполни задачу.», спец
/// 21.11.2026, 07-ответ.md, инвариант (d)). None — реальной реплики нет.
pub(crate) fn last_real_user_idx(messages: &[LlmMessage]) -> Option<usize> {
    let n = messages.len();
    if n == 0 {
        return None;
    }
    messages[..n - 1].iter().rposition(|m| m.role == "user")
}

/// Усечь самое крупное не-system сообщение (head/tail), чтобы влезть в лимит при
/// переполнении одним гигантом. Возвращает true, если что-то усечено.
///
/// ЗАДАНИЕ НЕПРИКОСНОВЕННО (PRP 04.11.26): последнее user-сообщение — это task
/// текущего прогона (в графе task пушится последним, в legacy — текущий
/// user_text). Свёртка задания в плейсхолдер = «агент данных не видел» (кейс
/// астролога 1793228120713: task 24K симв с картой был свёрнут в
/// `[свёрнуто 23258 симв]`, модель честно ответила «данных нет»). Поэтому
/// task исключён из кандидатов: если резать, кроме него, нечего — false, и
/// вызывающий отдаёт честную ошибку вместо тихой потери смысла.
pub(crate) fn truncate_largest<L, F>(
    messages: &mut Vec<LlmMessage>,
    budget_tokens: usize,
    token_count: F,
    log_cb: L,
) -> bool
where
    L: Fn(String),
    F: Fn(&[LlmMessage]) -> usize,
{
    // Защита инвариантов (спец 21.11.2026, 07-ответ.md): закреплённые
    // (pinned — фрейм агента), последний элемент (task текущего прогона) и
    // последняя РЕАЛЬНАЯ реплика пользователя исключены из кандидатов.
    // Раньше защищался только последний user — в графе это заглушка
    // «Выполни задачу.», и свёртка приходилась на текст юзера.
    let last_elem = messages.len().saturating_sub(1);
    let real_user = last_real_user_idx(messages);
    let mut best: Option<usize> = None;
    let mut best_len = 0usize;
    for (i, m) in messages.iter().enumerate().skip(1) {
        if m.is_pinned() || i == last_elem || Some(i) == real_user {
            continue;
        }
        if m.content.chars().count() > best_len {
            best_len = m.content.chars().count();
            best = Some(i);
        }
    }
    let idx = match best {
        Some(i) if best_len > 800 => i,
        _ => return false,
    };
    let content = messages[idx].content.clone();
    let (head, tail) = head_tail(&content, 400);
    let dropped = content.chars().count() - head.chars().count() - tail.chars().count();
    if dropped == 0 {
        return false;
    }
    messages[idx].content = format!("{} …[свёрнуто {} симв]… {}", head, dropped, tail);
    // Если всё ещё не влезаем — рекурсивно усекаем ещё сильнее (половина).
    if token_count(messages) > budget_tokens {
        let half = (head.chars().count() / 2).max(1);
        let (h2, t2) = head_tail(&content, half);
        let d2 = content.chars().count() - h2.chars().count() - t2.chars().count();
        messages[idx].content = format!("{} …[свёрнуто {} симв]… {}", h2, d2, t2);
    }
    log_cb(format!(
        "🗜️ Переполнение: усечено самое крупное сообщение (кроме защищённого задания) на {} симв.",
        dropped
    ));
    true
}
