//! Тесты компакции контекста.
//!
//! Перенесены из `compaction.rs` (декомпозиция 17.12.2026), имена и содержимое не менялись.
//! Импорт `LlmMessage` добавлен в файл-носитель (в исходнике жил в шапке файла,
//! тест-модуль брал его через glob родителя).

use super::*;
use crate::infra::LlmMessage;


    fn char_tokens(msgs: &[LlmMessage]) -> usize {
        msgs.iter().map(|m| m.content.chars().count()).sum()
    }

    fn big_tool_result(chars: usize) -> String {
        let body: String = std::iter::repeat('x').take(chars).collect();
        format!("[РЕЗУЛЬТАТ ИНСТРУМЕНТА bash]:\n{}", body)
    }

    #[test]
    fn head_tail_keeps_both_ends() {
        let s: String = std::iter::repeat('a').take(300).collect::<String>()
            + &"MIDDLE".repeat(60)
            + &std::iter::repeat('z').take(400).collect::<String>();
        let (h, t) = head_tail(&s, 400);
        assert!(h.starts_with('a'));
        assert!(t.ends_with('z'));
        assert!(h.chars().count() <= 400);
        assert!(t.chars().count() <= 400);
    }

    #[test]
    fn prunes_big_results_and_fits_budget() {
        let mut msgs = vec![LlmMessage {
            role: "system".to_string(),
            content: "sys".into(),
            ..Default::default()
        }];
        msgs.push(LlmMessage {
            role: "user".to_string(),
            content: "привет".into(),
            ..Default::default()
        });
        msgs.push(LlmMessage {
            role: "assistant".to_string(),
            content: "ок".into(),
            ..Default::default()
        });
        msgs.push(LlmMessage {
            role: "user".to_string(),
            content: big_tool_result(2000),
            ..Default::default()
        });
        let budget = char_tokens(&msgs) - 1000; // до pruning не влезаем
        let rep = compact_llm_messages(&mut msgs, budget, 4, char_tokens, |_| None, |_| {});
        assert_eq!(rep.tool_results_pruned, 1);
        assert!(msgs[3].content.contains("свёрнуто"));
        assert!(char_tokens(&msgs) <= budget, "должны влезть после pruning");
    }

    #[test]
    fn keeps_small_conversations_untouched() {
        let mut msgs = vec![LlmMessage {
            role: "system".to_string(),
            content: "sys".into(),
            ..Default::default()
        }];
        msgs.push(LlmMessage {
            role: "user".to_string(),
            content: "привет".into(),
            ..Default::default()
        });
        msgs.push(LlmMessage {
            role: "assistant".to_string(),
            content: "ок".into(),
            ..Default::default()
        });
        let rep = compact_llm_messages(&mut msgs, 100000, 4, char_tokens, |_| None, |_| {});
        assert_eq!(rep.tool_results_pruned, 0);
        assert!(!rep.history_compressed);
        assert_eq!(msgs.len(), 3);
    }

    #[test]
    fn summarizes_when_over_budget() {
        let mut msgs = vec![LlmMessage {
            role: "system".to_string(),
            content: "sys".into(),
            ..Default::default()
        }];
        for i in 0..10 {
            msgs.push(LlmMessage {
                role: "user".to_string(),
                content: format!("старое сообщение номер {}", i),
                ..Default::default()
            });
        }
        msgs.push(LlmMessage {
            role: "user".to_string(),
            content: "недавнее".into(),
            ..Default::default()
        });
        msgs.push(LlmMessage {
            role: "assistant".to_string(),
            content: "ответ".into(),
            ..Default::default()
        });
        // бюджет меньше реального, чтобы форсировать сжатие
        let budget = 60;
        let rep = compact_llm_messages(
            &mut msgs,
            budget,
            2,
            char_tokens,
            |_| Some("Краткое саммари старой переписки.".into()),
            |_| {},
        );
        assert!(rep.history_summarized, "ожидаем LLM-саммари");
        assert!(msgs.iter().any(|m| m.content.contains("[СЖАТАЯ ИСТОРИЯ]")));
        // Спец 21.11.2026 (07-ответ.md, инварианты): компакция сильнее бюджета
        // не бывает — если резать нечего (саммари, последняя реальная реплика
        // юзера и последний assistant защищены), цикл останавливается и промпт
        // МОЖЕТ остаться сверх бюджета: вызывающий отдаёт честный отказ движка
        // вместо тихой потери свежих сообщений (старое поведение дропало
        // «недавнее»/«ответ» под крошечный budget=60).
        assert!(
            msgs.iter().any(|m| m.content == "недавнее"),
            "последняя реальная реплика юзера выжила"
        );
        assert!(msgs.iter().any(|m| m.content == "ответ"), "последний assistant выжил");
    }

    #[test]
    fn fallback_to_truncate_when_summarize_fails() {
        let mut msgs = vec![LlmMessage {
            role: "system".to_string(),
            content: "sys".into(),
            ..Default::default()
        }];
        for i in 0..10 {
            msgs.push(LlmMessage {
                role: "user".to_string(),
                content: format!("старое сообщение номер {}: {}", i, "x".repeat(900)),
                ..Default::default()
            });
        }
        msgs.push(LlmMessage {
            role: "user".to_string(),
            content: "недавнее".into(),
            ..Default::default()
        });
        msgs.push(LlmMessage {
            role: "assistant".to_string(),
            content: "ответ".into(),
            ..Default::default()
        });
        let budget = 50;
        let rep = compact_llm_messages(&mut msgs, budget, 2, char_tokens, |_| None, |_| {});
        assert!(!rep.history_summarized);
        assert!(rep.history_truncated > 0, "ожидаем усечение head/tail");
        assert!(char_tokens(&msgs) <= budget + 1);
    }

    #[test]
    fn test_is_context_overflow_does_not_false_positive_on_diagnostics() {
        // Диагностическая строка из стрима содержит `n_ctx_slot = 12800`,
        // но НЕ является ошибкой переполнения!
        let diag = "STREAM_DIAGNOSTIC: n_ctx_slot = 12800, n_keep = 400";
        assert!(!is_context_overflow(diag), "диагностика n_ctx_slot не должна считать переполнением");

        // Настоящие ошибки переполнения
        assert!(is_context_overflow("prompt is too long for context size"));
        assert!(is_context_overflow("context length exceeded"));
        assert!(is_context_overflow("request exceeds the available context size"));
        assert!(is_context_overflow("n_ctx exceeded"));
    }

    #[test]
    fn test_is_server_unavailable_detects_network_and_process_failures() {
        assert!(is_server_unavailable("os error 10061"));
        assert!(is_server_unavailable("os error 10054"));
        assert!(is_server_unavailable("connection refused"));
        assert!(is_server_unavailable("health_failed"));
        assert!(!is_server_unavailable("prompt is too long"));
    }

    /// Реальная строка из лога юзера (GTX 1070 Ti, 24.09.2026): таймаут стрима
    /// содержал `n_ctx_slot = 19968` в stderr_tail и попадал в
    /// `is_context_overflow`, из-за чего `truncate_largest` резал сообщение
    /// на 22 символа и запрос уходил заново — четыре бесполезные попытки.
    /// Таймаут не должен выглядеть как переполнение контекста.
    #[test]
    fn test_stream_timeout_is_not_context_overflow() {
        let user_log_error = concat!(
            "STREAM_DIAGNOSTIC [stream-retry-before-first-token]",
            "Ошибка чтения потока генерации: error decoding response body → operation timed out",
            " | response=HTTP 200 HTTP/1.1; type=text/event-stream",
            " | elapsed_ms=30009 | first_token_ms=нет | raw_lines=0 | events=0 | bytes=0",
            " | stderr_tail= srv load_model: initializing, n_slots = 4, n_ctx_slot = 19968,",
            " kv_unified = 'true'"
        );
        assert!(
            !is_context_overflow(user_log_error),
            "таймаут стрима не должен считаться переполнением контекста"
        );
        assert!(
            is_stream_timeout(user_log_error),
            "таймаут стрима обязан распознаваться как таймаут обмена"
        );
    }

    #[test]
    fn test_stream_timeout_recognises_all_phase_markers() {
        assert!(is_stream_timeout("Движок не ответил HTTP-статусом за 300 сек (слот занят очередью)."));
        assert!(is_stream_timeout("prompt eval не завершился за 600 сек (движок считает промпт)"));
        assert!(is_stream_timeout("генерация остановилась: нет данных от движка 60 сек"));
    }

    /// Мёртвый сервер — не таймаут обмена: там нужен перезапуск движка, а не
    /// повтор запроса в тот же слот.
    #[test]
    fn test_stream_timeout_excludes_dead_server() {
        assert!(!is_stream_timeout("os error 10061: connection refused"));
        assert!(!is_stream_timeout("server_exited: код 1"));
        assert!(!is_stream_timeout("prompt is too long for context size"));
    }

    /// Детектор таймаута не должен ловить обычные ошибки — иначе ретрай
    /// превратится в цикл повторов на любом сбое.
    #[test]
    fn test_stream_timeout_ignores_unrelated_errors() {
        assert!(!is_stream_timeout(""));
        assert!(!is_stream_timeout("llama-server: HTTP 400 Bad Request"));
        assert!(!is_stream_timeout("Ошибка создания HTTP-клиента"));
    }

    /// G4 (21.10.2026): облачный «тайм-аут тишины» ([cloud_timeout]) —
    /// повторяемый транспортный отказ: шлюз мог ожить → тайм-аут-класс.
    /// Точный Display плагина (client_error.rs) вставлен машинообразно.
    #[test]
    fn test_cloud_timeout_is_stream_timeout_not_overflow() {
        let cloud_timeout = "Облачный роутер не отдавал данных ≥600 c (фаза: body). \
Живая очередь отвечает хоть байтами; полная тишина — это мёртвое соединение. \
Повторите позже или смените модель [cloud_timeout]";
        assert!(
            is_stream_timeout(cloud_timeout),
            "облачное молчание обязано распознаваться как тайм-аут"
        );
        assert!(
            !is_context_overflow(cloud_timeout),
            "облачное молчание НЕ переполнение контекста — усечение текста бессмысленно"
        );
        assert!(
            !is_server_unavailable(cloud_timeout),
            "облачное молчание НЕ «мёртвый сервер» — шлюз жив и сам решит, когда открыть ретрай"
        );
    }

    /// G4: штатная отмена юзером ([cloud_cancelled]) — не тайм-аут:
    /// ретрай после «Стоп» против воли человека запрещён.
    #[test]
    fn test_cloud_cancelled_is_not_stream_timeout() {
        let cancelled =
            "Прервано пользователем (облачный запрос отменён, фаза: body) [cloud_cancelled]";
        assert!(
            !is_stream_timeout(cancelled),
            "отмена юзера не должна триггерить ретрай"
        );
        assert!(!is_context_overflow(cancelled));
        assert!(!is_server_unavailable(cancelled));
    }

    /// Обрыв ответа на середине (инцидент 25.10.2026, terminated-стримы) —
    /// повторяемый транспортный отказ: ретраится как «сервер недоступен»,
    /// не режет текст и не молчит.
    #[test]
    fn test_cloud_truncated_is_server_unavailable() {
        let truncated = "Провайдер оборвал ответ на середине: успело прийти 872 симв., \
но признак конца стрима ([DONE]/finish_reason) не пришёл. Причину обрыва провайдер \
не передал — это транспортный сбой, повтор запроса, как правило, помогает [cloud_truncated]";
        assert!(
            is_server_unavailable(truncated),
            "обрыв стрима — повторяемый транспортный отказ (ретрай)"
        );
        assert!(!is_stream_timeout(truncated));
        assert!(!is_context_overflow(truncated));
    }

    /// HTTP 5xx и обрыв тела — ретраятся; 4xx — дефект конфигурации, нет.
    /// «Google рвётся — это норма» (решение владельца 26.10.2026).
    #[test]
    fn test_http_5xx_and_body_break_are_retryable_but_not_4xx() {
        assert!(is_server_unavailable(
            "/v1/chat/completions: HTTP 502 fetch failed (ECONNRESET)"
        ));
        assert!(is_server_unavailable(
            "9router /v1/chat/completions (стрим не дочитан): connection reset"
        ));
        assert!(!is_server_unavailable(
            "/v1/chat/completions: HTTP 401 Unauthorized {\"error\":{\"message\":\"Missing API key\"}}"
        ));
        assert!(!is_server_unavailable(
            "/v1/chat/completions: HTTP 400 Bad Request"
        ));
    }

    fn msg(role: &str, content: &str) -> LlmMessage {
        LlmMessage {
            role: role.to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    fn huge(chars: usize) -> String {
        "д".repeat(chars)
    }

    /// Т1 (PRP 04.11.26): при переполнении усекается ИСТОРИЯ, задание цело —
    /// кейс астролога: task с данными карты не сворачивается в плейсхолдер.
    #[test]
    fn truncate_largest_never_touches_last_user_task() {
        let mut msgs = vec![msg("system", &huge(200)), msg("assistant", &huge(3000))];
        msgs.push(msg("user", &format!("Вопрос пользователя {}", huge(24000))));
        let before_task = msgs[2].content.clone();
        let cut = truncate_largest(&mut msgs, 100, char_tokens, |_| {});
        assert!(cut, "история должна быть усечена");
        assert_eq!(msgs[2].content, before_task, "задание (последний user) неприкосновенно");
        assert!(msgs[1].content.contains("свёрнуто"), "усечено крупнейшее не-task сообщение");
    }

    /// Т2: кроме system и задания резать нечего → false (честный отказ
    /// вместо тихой свёртки смысла).
    #[test]
    fn truncate_largest_returns_false_when_only_task_remains() {
        let mut msgs = vec![msg("system", &huge(14000))];
        msgs.push(msg("user", &format!("Задание {}", huge(24000))));
        let before = msgs[1].content.clone();
        let cut = truncate_largest(&mut msgs, 100, char_tokens, |_| {});
        assert!(!cut, "резать нечего: только system и задание");
        assert_eq!(msgs[1].content, before, "задание не тронуто");
    }

    /// Т3: рекурсивное углубление усечения не выбирает задание И последнюю
    /// реальную реплику юзера (спец 21.11.2026, 07-ответ.md) — мишень теперь
    /// крупнейший незащищённый (assistant). Старое поведение резало
    /// реплику юзера huge(2000): защищался только последний user (task).
    #[test]
    fn truncate_largest_deep_cut_still_skips_task() {
        let mut msgs = vec![msg("system", &huge(200)), msg("user", &huge(2000))];
        msgs.push(msg("assistant", &huge(1800)));
        msgs.push(msg("user", &format!("Задание {}", huge(24000))));
        let cut = truncate_largest(&mut msgs, 1, char_tokens, |_| {});
        assert!(cut);
        assert!(msgs[3].content.contains("Задание"), "задание цело после углубления");
        assert_eq!(msgs[1].content, huge(2000), "последняя реальная реплика юзера НЕ усечена");
        assert!(msgs[2].content.contains("свёрнуто"), "углубление применилось к крупнейшему незащищённому");
    }

    /// Т4: слой 4 (жёсткий drop старейших) не дропает задание — последний
    /// элемент массива и последний user выживают всегда.
    #[test]
    fn layer4_hard_drop_keeps_task() {
        let mut msgs = vec![
            msg("system", "sys"),
            msg("user", "старейшее 1"),
            msg("assistant", "старейшее 2"),
            msg("user", "старейшее 3"),
            msg("assistant", "старейшее 4"),
            msg("user", &format!("Задание {}", huge(600))),
        ];
        let rep = compact_llm_messages(&mut msgs, 30, 4, char_tokens, |_| None, |_| {});
        assert!(rep.old_messages_dropped > 0, "слой 4 сработал");
        let last = msgs.last().expect("массив не пуст");
        assert!(last.content.contains("Задание"), "задание не дропнуто слоем 4");
    }

    /// Спец 21.11.2026 (07-ответ.md, инвариант (b)): закреплённый фрейм агента
    /// (pinned сразу после system) переживает ВСЕ слои компакции — включая
    /// last-resort дроп. Ход 09:53 21.11.2026: фрейм срезался первым →
    /// «говорящий агент не видит ни одного сообщения юзера и своего фрейма».
    #[test]
    fn pinned_frame_survives_all_compaction_layers() {
        let mut msgs = vec![
            msg("system", "sys"),
            msg("user", &huge(3000)).with_pinned(true),
        ];
        for i in 0..8 {
            msgs.push(msg("user", &format!("старое сообщение {}", i)));
            msgs.push(msg("assistant", &huge(900)));
        }
        msgs.push(msg("user", "Задание"));
        let rep = compact_llm_messages(&mut msgs, 40, 4, char_tokens, |_| None, |_| {});
        assert!(
            rep.old_messages_dropped > 0 || rep.history_truncated > 0,
            "компакция сработала"
        );
        assert_eq!(msgs[1].content, huge(3000), "pinned-фрейм не усечён и не удалён");
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs.last().unwrap().content, "Задание", "task цел");
    }

    /// Спец 21.11.2026 (07-ответ.md, инвариант (d)): последняя РЕАЛЬНАЯ реплика
    /// юзера не дропается слоем 4 — даже когда кроме неё и task резать нечего
    /// (честный отказ вместо потери текста пользователя).
    #[test]
    fn layer4_never_drops_last_real_user_message() {
        let mut msgs = vec![
            msg("system", "sys"),
            msg("user", "я мужчина, болит голова"),
            msg("assistant", &huge(900)),
            msg("user", "Задание"),
        ];
        let rep = compact_llm_messages(&mut msgs, 30, 2, char_tokens, |_| None, |_| {});
        assert!(rep.old_messages_dropped >= 1, "слой 4 дропнул сообщение");
        assert!(
            msgs.iter().any(|m| m.content == "я мужчина, болит голова"),
            "последняя реальная реплика юзера выжила"
        );
        assert_eq!(msgs.last().unwrap().content, "Задание", "task цел");
    }

    /// Инвариант (d): в графе последний user — заглушка «Выполни задачу.»;
    /// реальная реплика юзера лежит РАНЬШЕ. Helper находит именно её.
    #[test]
    fn last_real_user_idx_finds_real_user_not_task_stub() {
        let msgs = vec![
            msg("system", "sys"),
            msg("user", "реальная реплика юзера"),
            msg("assistant", "ответ"),
            msg("user", "Выполни задачу."),
        ];
        assert_eq!(last_real_user_idx(&msgs), Some(1));
        // Нет реальной реплики (только заглушка-task) → None.
        let only_task = vec![msg("system", "sys"), msg("user", "Выполни задачу.")];
        assert_eq!(last_real_user_idx(&only_task), None);
        // Пустой массив → None.
        assert_eq!(last_real_user_idx(&[]), None);
    }
