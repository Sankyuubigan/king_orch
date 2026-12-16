//! Компакция контекста LLM.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    #[test]
    fn compact_llm_messages_prunes_big_results_and_fits_budget() {
        let char_tokens =
            |msgs: &[LlmMessage]| msgs.iter().map(|m| m.content.chars().count()).sum();
        let mut msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: "SYS".to_string(),
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: "[РЕЗУЛЬТАТ ИНСТРУМЕНТА big_tool]:\n".to_string() + &"x".repeat(5000),
                ..Default::default()
            },
            LlmMessage {
                role: "assistant".to_string(),
                content: "A".repeat(4000),
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: "B".repeat(4000),
                ..Default::default()
            },
            LlmMessage {
                role: "assistant".to_string(),
                content: "C".repeat(4000),
                ..Default::default()
            },
        ];
        // бюджет в «токенах» (в тесте 1 символ = 1 токен) чуть больше суммы после
        // сворачивания крупного результата, чтобы сработал слой 1, но не удаление.
        compact_llm_messages(&mut msgs, 13000, 4, char_tokens, |_| None, |_| {});
        let total: usize = msgs[1..].iter().map(|m| m.content.chars().count()).sum();
        assert!(total <= 13000, "должны влезть в бюджет, получено {}", total);
        // system-промпт сохранён целиком
        assert_eq!(msgs[0].content, "SYS");
        // крупный результат инструмента свёрнут head/tail (слой 1 сработал)
        assert!(msgs.iter().any(
            |m| m.content.contains("свёрнуто") && m.content.contains("[РЕЗУЛЬТАТ ИНСТРУМЕНТА")
        ));
    }

    #[test]
    fn compact_llm_messages_keeps_small_conversations_untouched() {
        let char_tokens =
            |msgs: &[LlmMessage]| msgs.iter().map(|m| m.content.chars().count()).sum();
        let mut msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: "SYS".to_string(),
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: "привет".to_string(),
                ..Default::default()
            },
            LlmMessage {
                role: "assistant".to_string(),
                content: "здравствуй".to_string(),
                ..Default::default()
            },
        ];
        compact_llm_messages(&mut msgs, 6000, 4, char_tokens, |_| None, |_| {});
        assert_eq!(msgs.len(), 3, "маленький диалог не трогаем");
    }
