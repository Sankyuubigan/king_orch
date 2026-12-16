//! Todo-инструмент и его персистентность в сессии.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    #[test]
    fn todo_tool_add_list_done_persists_in_session() {
        let mut msgs: Vec<ChatMessage> = Vec::new();
        let r = run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "add", "title": "написать тест"}),
            &mut msgs,
            "coder_x",
        );
        assert!(
            r.contains("Добавлена задача"),
            "добавление должно подтвердиться"
        );

        let l = run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "list"}),
            &mut msgs,
            "coder_x",
        );
        assert!(l.contains("написать тест"));
        assert!(l.contains("[ ]"), "новая задача невыполнена");

        let d = run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "done", "index": 1}),
            &mut msgs,
            "coder_x",
        );
        assert!(d.contains("отмечена выполненной"));

        // Состояние должно пережить вызов и лежать в сессии (thought todo::coder_x).
        let persisted = read_todos(&msgs, "coder_x");
        assert_eq!(persisted.len(), 1);
        assert!(persisted[0].1, "задача отмечена выполненной в сессии");
    }

    #[test]
    fn todo_tool_clear_empties_list() {
        let mut msgs: Vec<ChatMessage> = Vec::new();
        run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "add", "title": "задача"}),
            &mut msgs,
            "research_x",
        );
        run_todo_tool(
            "todo_write",
            &serde_json::json!({"action": "clear"}),
            &mut msgs,
            "research_x",
        );
        assert!(
            read_todos(&msgs, "research_x").is_empty(),
            "после clear список пуст"
        );
    }
