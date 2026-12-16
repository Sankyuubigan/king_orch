//! Верификация research-агентов: инструменты обязаны доходить до модели.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    // ─────────────────────────── Верификация research-агентов ───────────────────────────
    // Регрессия 14.08.26: docs_researcher/web_researcher отвечали «по памяти» и не вызывали
    // WebFetch. Эти тесты фиксируют контракт: инструменты верификации обязаны доходить до модели.

    #[test]
    fn docs_researcher_prompt_guarantees_webfetch_reaches_the_model() {
        let agent = real_agent("research/backend/docs_researcher");
        // docs_fetcher больше не MCP-сервер: тулы нативные (крейт fetch-tools),
        // агент объявляет их в `tools:` фронтматтера.
        assert!(
            agent.mcp_servers.iter().all(|s| s != "docs_fetcher"),
            "docs_fetcher обязан быть нативным, а не mcp-сервером, есть: {:?}",
            agent.mcp_servers
        );
        assert!(
            agent.current_date,
            "docs_researcher должен иметь current_date: true (протокол актуальности)"
        );

        let fetch_tools = crate::infra::fetch_tool_schemas(&agent.tools);
        for t in ["WebFetch", "FetchArticle", "FetchGithubReadme"] {
            assert!(
                fetch_tools.iter().any(|(_, name, _)| name == t),
                "агент обязан объявить нативный тул {t}, есть: {:?}",
                fetch_tools.iter().map(|(_, n, _)| n.clone()).collect::<Vec<_>>()
            );
        }

        let mut all_tools = fetch_tools;
        all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));
        all_tools.extend(runtime::builtin_tools());
        let sp = build_system_prompt(&agent, &[], true, &all_tools, 2048, None, false, false, false);

        for t in [
            "WebFetch",
            "FetchArticle",
            "FetchGithubReadme",
            "WebSearch",
            "SearxngSearch",
            "emit_signal",
        ] {
            assert!(sp.contains(t), "промпт docs_researcher не содержит '{t}'");
        }
        assert!(sp.contains("[ДОСТУПНЫЕ ИНСТРУМЕНТЫ]"));
        assert!(
            sp.contains("ЗАПРЕЩЕНО") && sp.contains("WebFetch"),
            "промпт обязан содержать обязательный протокол верификации"
        );
    }

    #[test]
    fn web_researcher_prompt_guarantees_webfetch_reaches_the_model() {
        let agent = real_agent("research/backend/web_researcher");
        assert!(
            agent.mcp_servers.iter().all(|s| s != "docs_fetcher"),
            "docs_fetcher обязан быть нативным, а не mcp-сервером, есть: {:?}",
            agent.mcp_servers
        );
        let mut all_tools = crate::infra::fetch_tool_schemas(&agent.tools);
        all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));
        all_tools.extend(runtime::builtin_tools());
        let sp = build_system_prompt(&agent, &[], true, &all_tools, 2048, None, false, false, false);
        assert!(
            sp.contains("WebFetch"),
            "промпт web_researcher не содержит WebFetch"
        );
        assert!(sp.contains("WebSearch"));
        assert!(sp.contains("SearxngSearch"));
    }

    /// Гипотеза 14.08.26: модель сама не вызывает WebFetch даже когда промпт требует
    /// верификации (Q2: serde 1.0.215 вместо реальной 1.0.229). Реальная модель, реальный
    /// промпт: pass = вызов инструмента, fail = ответ текстом по памяти.
    /// Запуск: TEST_MODEL_PATH=... test.bat "docs_researcher_calls_tool_instead_of_guessing_version -- --ignored"
    #[test]
    #[ignore]
    fn docs_researcher_calls_tool_instead_of_guessing_version() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let agent = real_agent("research/backend/docs_researcher");
        let mut all_tools = crate::infra::fetch_tool_schemas(&agent.tools);
        all_tools.extend(crate::infra::web_tool_schemas(&agent.tools));
        all_tools.extend(runtime::builtin_tools());
        let mut system_prompt =
            build_system_prompt(&agent, &[], true, &all_tools, 2048, None, false, false, false);
        system_prompt.push_str("\n\n[КРИТИЧЕСКОЕ ОГРАНИЧЕНИЕ]\n");
        system_prompt.push_str(prompt::CRITICAL_LIMIT_BLOCK);

        let user_text = "Узнай и сообщи: какая сейчас последняя версия крейта serde? НЕ называй версию по памяти — прочитай официальную страницу через WebFetch и назови версию из неё.";

        let engine_dir =
            crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir());
        // В тестовой сборке движок не лежит рядом с exe — берём директорию из конфига приложения.
        let engine_dir = if engine_dir.join("backends").exists() {
            engine_dir
        } else {
            std::env::var("APPDATA")
                .ok()
                .map(|a| {
                    Path::new(&a)
                        .join("com.kingorch.app")
                        .join("app_config.json")
                })
                .and_then(|cfg| fs::read_to_string(cfg).ok())
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|v| {
                    v.get("llamacpp_dir")
                        .and_then(|d| d.as_str())
                        .map(PathBuf::from)
                })
                .filter(|p| p.join("backends").exists())
                .unwrap_or(engine_dir)
        };
        let engine = LlamaEngine::new(
            &engine_dir,
            &model_path,
            8192,
            false,
            false,
            0,
            &|_| {},
            |_| {},
        )
        .unwrap();
        let params = ModelParams::default();

        let msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: system_prompt,
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: user_text.to_string(),
                ..Default::default()
            },
        ];
        let cancel = Arc::new(AtomicBool::new(false));
        let gen = engine
            .generate_chat(
                &msgs,
                1024,
                &params,
                "Auto",
                false,
                cancel,
                "test:docs_researcher_tool",
                None,
                |_, _| {},
                |_| {},
            )
            .unwrap();
        let response = gen.text;
        println!("=== RAW RESPONSE ===\n{}\n=== END ===", response);

        match parse_tool_call(&response) {
            Some((tool, args, _)) => {
                println!("TOOL CALL: {tool} {args}");
                assert!(
                    tool == "WebFetch" || tool == "WebSearch" || tool == "FetchArticle",
                    "инструмент '{tool}' не является инструментом верификации"
                );
            }
            None => {
                let preview: String = response.chars().take(500).collect();
                panic!("Модель ответила текстом, не вызвав инструмент верификации (гипотеза подтверждена). Ответ: {preview}");
            }
        }
    }
