//! Сборка worst-промпта и секций инструментов.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    #[test]
    fn worst_agent_prompt_picks_longest_system_prompt() {
        let agents = vec![
            make_agent("short", "коротко"),
            make_agent("long", &"очень длинный системный промпт ".repeat(20)),
            make_agent("medium", &"средний ".repeat(5)),
        ];
        let wf = parse_wf(
            "name: test\nnodes:\n  - id: n1\n    type: llm_worker\n    agent: short\n  - id: n2\n    type: llm_worker\n    agent: long\n  - id: n3\n    type: llm_worker\n    agent: medium\nedges: []\n",
        );

        let (prompt, has_tools) = build_worst_agent_prompt(&agents, &wf, &[]);
        assert!(
            prompt.contains("очень длинный системный промпт"),
            "должен выбраться самый длинный агент"
        );
        assert!(
            !prompt.contains("коротко"),
            "короткий агент не должен попасть в результат"
        );
        assert!(!has_tools, "у тестовых агентов нет инструментов");
    }

    #[test]
    fn worst_agent_prompt_ignores_sub_workflow_and_non_worker_nodes() {
        let agents = vec![make_agent("worker_a", "промпт воркера А")];
        let wf = parse_wf(
            "name: test\nnodes:\n  - id: sub\n    type: sub_workflow\n    workflow: other_graph\n  - id: w\n    type: llm_worker\n    agent: worker_a\nedges: []\n",
        );

        let (prompt, _) = build_worst_agent_prompt(&agents, &wf, &[]);
        assert!(prompt.contains("промпт воркера А"));
    }

    #[test]
    fn worst_agent_prompt_empty_when_no_workers() {
        let agents: Vec<AgentProfile> = vec![];
        let wf = parse_wf("name: test\nnodes:\n  - id: r\n    type: return\nedges: []\n");

        let (prompt, has_tools) = build_worst_agent_prompt(&agents, &wf, &[]);
        assert_eq!(prompt, "");
        assert!(!has_tools, "без llm_worker-узлов инструментов нет");
    }

    #[test]
    fn legacy_agent_with_mcp_servers_gets_tools_in_prompt() {
        let mut agent = make_agent("search", "ты поисковик");
        agent.mcp_servers = vec!["docs_fetcher".to_string()];
        let tools = runtime::builtin_tools();
        let sp = build_system_prompt(&agent, &[], true, &tools, 2048, None, false, false, false);
        assert!(
            sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"),
            "legacy-ветка: агент с mcp_servers обязан получать список инструментов"
        );
        assert!(sp.contains("emit_signal"));
        assert!(sp.contains("[ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"));
    }

    #[test]
    fn legacy_agent_without_tools_has_no_tools_section() {
        let agent = make_agent("plain", "просто агент");
        let sp = build_system_prompt(&agent, &[], false, &[], 2048, None, false, false, false);
        assert!(!sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"));
        assert!(!sp.contains("[ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"));
    }

    #[test]
    fn method3_agent_with_tools_skips_legacy_sections() {
        let mut agent = make_agent("validator", "валидатор данных");
        agent.tools = vec!["emit_signal".to_string()];
        let tools = vec![(
            "emit_signal".to_string(),
            "emit_signal".to_string(),
            serde_json::json!({"description": "Save signal"}),
        )];
        let contract = crate::domain::signals::SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": { "e1": { "type": "boolean" } },
                "required": ["e1"]
            }),
        };
        let sp = build_system_prompt(&agent, &[], true, &tools, 2048, Some(&contract), false, false, false);
        assert!(
            !sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"),
            "Method 3-агент НЕ должен получать [ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"
        );
        assert!(
            !sp.contains("[ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"),
            "Method 3-агент НЕ должен получать [ПРАВИЛА ВЫЗОВА ИНСТРУМЕНТОВ]"
        );
    }

    #[test]
    fn agent_with_current_date_flag_gets_date_block() {
        let mut agent = make_agent("dated", "поисковый агент");
        agent.current_date = true;
        let sp = build_system_prompt(&agent, &[], false, &[], 2048, None, false, false, false);
        assert!(
            sp.contains("[ТЕКУЩАЯ ДАТА]"),
            "агент с current_date: true обязан получать блок даты"
        );
        assert!(
            sp.starts_with("[ТЕКУЩАЯ ДАТА]"),
            "блок даты должен быть в начале промпта"
        );
        assert!(
            sp.contains("Сегодня"),
            "блок обязан содержать слово «Сегодня»"
        );
        assert!(sp.contains("ЕДИНСТВЕННЫЙ источник истины"));
        assert!(
            sp.contains("поисковый агент"),
            "тело агента сохраняется после блока даты"
        );
    }

    #[test]
    fn agent_without_current_date_flag_has_no_date_block() {
        let agent = make_agent("plain", "обычный агент");
        let sp = build_system_prompt(&agent, &[], false, &[], 2048, None, false, false, false);
        assert!(
            !sp.contains("[ТЕКУЩАЯ ДАТА]"),
            "агент без флага не должен получать блок даты"
        );
    }

    #[test]
    fn worst_agent_prompt_marks_tools_when_worker_has_mcp_servers() {
        let mut agent = make_agent("search", "промпт поисковика");
        agent.mcp_servers = vec!["docs_fetcher".to_string(), "knowledge_api".to_string()];
        let wf = parse_wf(
            "name: test\nnodes:\n  - id: n1\n    type: llm_worker\n    agent: search\nedges: []\n",
        );

        let (prompt, has_tools) = build_worst_agent_prompt(&[agent], &wf, &[]);
        assert!(has_tools, "агент с mcp_servers даёт has_tools=true");
        assert!(prompt.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"));
        assert!(prompt.contains("emit_signal"));
    }
