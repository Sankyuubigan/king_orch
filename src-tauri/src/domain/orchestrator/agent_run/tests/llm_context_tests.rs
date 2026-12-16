//! LLM-тесты слота контекста и отсутствия свёртки задания (#[ignore]).
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    #[test]
    #[ignore]
    fn startup_context_23513_reproduction() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let project_dir = workspace_root();
        let agents_dir = project_dir.join("agents");
        let agents = load_agents(&agents_dir).expect("agents load");
        let workflows = crate::domain::workflow_engine::parser::load_workflows(&agents_dir)
            .expect("workflows load");
        let workflow = workflows
            .iter()
            .find(|workflow| workflow.name == "Психотерапевт")
            .expect("psychotherapist workflow");
        let history = vec![ChatMessage {
            id: Some("msg_0".to_string()),
            msg_type: "message".to_string(),
            content: synthetic_text(1177),
            sub_calls: None,
            author: Some("user".to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: None,
            author_name: None,
        }];
        let user_text = synthetic_text(1177);
        let (with_history, _has_tools) = build_worst_agent_prompt(&agents, workflow, &history);
        let (without_history, _) = build_worst_agent_prompt(&agents, workflow, &[]);
        let history_chars: usize = llm_history(&history)
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        // Слот = окно модели из GGUF (fallback 28672 для битого gguf) — стартовая
        // оценка промпта в формуле слота больше не участвует.
        let expected_context = crate::infra::extract_context_length(&model_path).unwrap_or(28672);
        println!(
            "CALC worst_with_history={} worst_without_history={} history_chars={} user_chars={} model_window={}",
            with_history.chars().count(),
            without_history.chars().count(),
            history_chars,
            user_text.chars().count(),
            expected_context
        );

        let cancel = Arc::new(AtomicBool::new(false));
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let log_sink = logs.clone();
        let cancel_for_log = cancel.clone();
        let log_cb = move |message: String| {
            println!("CONTEXT_RUN: {}", message);
            if message.contains("Слот движка") {
                cancel_for_log.store(true, Ordering::SeqCst);
            }
            if let Ok(mut sink) = log_sink.lock() {
                sink.push(message);
            }
        };
        let result = run_chat(
            log_cb,
            |_, _| {},
            |_| {},
            |_| {},
            |_| {},
            agents_dir,
            project_dir.join("src-tauri/bin"),
            PathBuf::from(
                crate::infra::load_config_early()
                    .llamacpp_dir
                    .expect("llamacpp_dir"),
            ),
            model_path.clone(),
            "main_conversation_flow".to_string(),
            user_text,
            history,
            Vec::new(),
            28672,
            5632,
            false,
            false,
            1500,
            ModelParams::default(),
            "Auto".to_string(),
            None,
            None,
            cancel,
            Arc::new(Mutex::new(StreamMeta::default())),
            None,
            "test-context-23513".to_string(),
            None,
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            Some(project_dir.join("test").to_string_lossy().to_string()),
            None,
        );
        println!("CONTEXT_RUN_RESULT: {:?}", result.as_ref().map(|_| "ok"));
        let context_line = logs
            .lock()
            .expect("logs lock")
            .iter()
            .find(|line| line.contains("Слот движка"))
            .cloned()
            .expect("slot log");
        println!("CONTEXT_CAPTURED: {}", context_line);
        // Слот = окно модели из GGUF (вариант B); при недоступном окне — явный fallback в логе.
        match crate::infra::extract_context_length(&model_path) {
            Some(window) => assert!(
                context_line.contains(&format!("Слот движка: {} токенов", window)),
                "слот должен равняться окну модели из GGUF: {context_line}"
            ),
            None => assert!(
                context_line.contains("fallback на config.context_size"),
                "окно модели недоступно — лог обязан показать fallback: {context_line}"
            ),
        }
    }

    /// Репродукция кейса астролога 1793228120713 на том же промпте-объёме:
    /// история ~14080 симв (сводка + база знаний) + задание ~24058 симв
    /// (JSON карты от тулов) ≈ 14014 ток. Гейты (зафиксированы ДО прогона):
    ///   G1 — слот в логе равен окну модели из GGUF (Шаг A, вариант B);
    ///   G2 — при окне ≥ 16300 ток ни компакция, ни truncate_largest не трогают
    ///        задание (нет «🗜️», нет «не уложила», нет «не помещается»);
    ///   G3 — при малом окне (< 16300) прогон обязан честно заявить отказ
    ///        («не уложила»/«не помещается») вместо тихой свёртки задания.
    /// Отмена — по началу генерации («LLM вызов #1»): промпт и компакция к
    /// этому моменту уже собраны, минуты на реальную генерацию не тратим.
    #[test]
    #[ignore]
    fn astro_case_full_prompt_slot_and_no_collapse() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let project_dir = workspace_root();
        let agents_dir = project_dir.join("agents");
        load_agents(&agents_dir).expect("agents load");
        let history = vec![ChatMessage {
            id: Some("msg_0".to_string()),
            msg_type: "message".to_string(),
            content: synthetic_text(14080),
            sub_calls: None,
            author: Some("user".to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: None,
            author_name: None,
        }];
        let user_text = synthetic_text(24058);
        let cancel = Arc::new(AtomicBool::new(false));
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let log_sink = logs.clone();
        let cancel_for_log = cancel.clone();
        let log_cb = move |message: String| {
            println!("ASTRO_RUN: {}", message);
            if message.contains("LLM вызов #1") {
                cancel_for_log.store(true, Ordering::SeqCst);
            }
            if let Ok(mut sink) = log_sink.lock() {
                sink.push(message);
            }
        };
        let result = run_chat(
            log_cb,
            |_, _| {},
            |_| {},
            |_| {},
            |_| {},
            agents_dir,
            project_dir.join("src-tauri/bin"),
            PathBuf::from(
                crate::infra::load_config_early()
                    .llamacpp_dir
                    .expect("llamacpp_dir"),
            ),
            model_path.clone(),
            "main_conversation_flow".to_string(),
            user_text,
            history,
            Vec::new(),
            28672,
            5632,
            false,
            false,
            1500,
            ModelParams::default(),
            "Auto".to_string(),
            None,
            None,
            cancel,
            Arc::new(Mutex::new(StreamMeta::default())),
            None,
            "test-astro-1793228120713".to_string(),
            None,
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            Some(project_dir.join("test").to_string_lossy().to_string()),
            None,
        );
        println!("ASTRO_RUN_RESULT: {:?}", result);
        let all_logs = logs.lock().expect("logs lock").clone();
        let slot_line = all_logs
            .iter()
            .find(|line| line.contains("Слот движка"))
            .cloned()
            .expect("slot log");
        println!("ASTRO_SLOT: {}", slot_line);
        // G1: слот = окно модели из GGUF (вариант B), не стартовая оценка.
        match crate::infra::extract_context_length(&model_path) {
            Some(window) => assert!(
                slot_line.contains(&format!("Слот движка: {} токенов", window)),
                "слот должен равняться окну модели из GGUF: {slot_line}"
            ),
            None => assert!(
                slot_line.contains("fallback на config.context_size"),
                "окно модели недоступно — лог обязан показать fallback: {slot_line}"
            ),
        }
        let window = crate::infra::extract_context_length(&model_path).unwrap_or(28672);
        let any_line_contains = |needles: &[&str]| {
            needles
                .iter()
                .any(|needle| all_logs.iter().any(|line| line.contains(needle)))
        };
        if window >= 16300 {
            // G2: большой слот — ни одна свёртка не имеет права тронуть задание.
            assert!(
                !any_line_contains(&["🗜️", "Компакция не уложила", "не помещается"]),
                "при окне {window} ток промпт ~14-15К обязан пройти без свёрток и отказов"
            );
        } else {
            // G3: малое окно — отказ обязан быть ЧЕСТНЫМ (Шаг 2/3), не «данных нет».
            assert!(
                any_line_contains(&["Компакция не уложила", "не помещается"]),
                "при окне {window} ток обязан появиться честный отказ (Шаг 2/3)"
            );
        }
    }
