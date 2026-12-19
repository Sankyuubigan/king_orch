//! Чистые вердикты прогона: mmproj, tool_choice, обрыв reasoning, disable_reasoning, докачка, многоточие.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    #[test]
    fn mmproj_resolve_needed_requires_vision_images_local_unresolved() {
        // PRP 04.11.26 Шаг 3: SSOT-предикат резолва mmproj оркестратором.
        assert!(mmproj_resolve_needed(true, false, true, false));
        // Нет vision-агента в графе — проектор не поднимаем (VRAM впустую).
        assert!(!mmproj_resolve_needed(false, false, true, false));
        // Нет картинок в контексте (ни текущих, ни исторических) — не нужен.
        assert!(!mmproj_resolve_needed(true, false, false, false));
        // Уже поднят api-фолбэком (вложения текущего запроса) — повтор не нужен.
        assert!(!mmproj_resolve_needed(true, true, true, false));
        // Облако: mmproj-механика не существует.
        assert!(!mmproj_resolve_needed(true, false, true, true));
    }

    /// GP3 (инцидент 20.10.2026): tool_choice живёт только при wire-тулах.
    /// Нативные агенты (tools[] приложены реально) → "auto";
    /// legacy/сигнальные агенты (тулов на wire нет) → None. Раньше вторым
    /// отправлялся "required" — локальный движок это молча игнорировал,
    /// но облако форвардит буквально и получает невалидный запрос
    /// (пустой стрим ×3 у validator).
    #[test]
    fn enforce_tool_choice_requires_wire_tools() {
        assert_eq!(resolve_enforce_tool_choice(true), Some("auto"));
        assert_eq!(resolve_enforce_tool_choice(false), None);
    }

    /// ТЗ спеца 16.12.2026 (reasoning-budget): таблица решений чистого
    /// вердикта перехвата принудительного обрыва канала размышлений.
    /// Стенда RunContext со stub-движком в хосте нет — интеграционный
    /// сценарий покрывается этой функцией + чтением порядка блоков;
    /// сам перехват (continue/break) живёт в цикле run_agent_node.
    #[test]
    fn reasoning_truncated_verdict_truth_table() {
        use ReasoningTruncatedVerdict::*;
        let name = |v: &ReasoningTruncatedVerdict| match v {
            Accept => "accept",
            RetryWithoutThinking => "retry",
            HonestError => "error",
        };
        let matches = |v: &ReasoningTruncatedVerdict, want: &str| name(v) == want;
        // Нет обрыва — попытку не трогаем при любом счётчике.
        assert!(matches(&reasoning_truncated_verdict(false, false, 1, 3), "accept"));
        assert!(matches(&reasoning_truncated_verdict(false, false, 3, 3), "accept"));
        // Обрыв, действие уже выполнено — НЕ отбрасываем (тул/сигнал цел).
        assert!(matches(&reasoning_truncated_verdict(true, true, 1, 3), "accept"));
        assert!(matches(&reasoning_truncated_verdict(true, true, 3, 3), "accept"));
        // Обрыв без действия ниже лимита — ретрай без размышлений.
        assert!(matches(&reasoning_truncated_verdict(false, true, 1, 3), "retry"));
        assert!(matches(&reasoning_truncated_verdict(false, true, 2, 3), "retry"));
        // Исчерпан общий лимит thinking_no_answer — честная ошибка.
        assert!(matches(&reasoning_truncated_verdict(false, true, 3, 3), "error"));
        assert!(matches(&reasoning_truncated_verdict(false, true, 4, 3), "error"));
    }

    /// Регресс-страж бага 1 (сессия 1797388289525, 16.12.2026): обрезанный
    /// черновик отвергнутой попытки не должен попадать ни в `thought`
    /// (messages[]), ни в `SubCall.thinking`. Обе точки пишутся ТОЛЬКО из
    /// `RunContext::push_thinking_message` (phase1_thinking) и
    /// `push_thoughts_for_attempt` (thought-сообщение), поэтому структурный
    /// инвариант — перехват `handle_reasoning_truncated` стоит в цикле ДО
    /// пуша мыслей (фикс `8c4d91e`, 17.12 00:11; сама сессия записана до него).
    /// Стенда RunContext со stub-движком в хосте нет, поэтому тест читает
    /// цикл как текст: перестановка блоков (пуш раньше перехвата) ломает этот
    /// тест — утечка снова станет возможной.
    #[test]
    fn truncated_attempt_guard_precedes_thought_push() {
        let src = include_str!("../loop.rs");
        let guard = src
            .find("ctx.handle_reasoning_truncated(")
            .expect("перехват обрыва reasoning обязан вызываться в цикле прогона");
        let push = src
            .find("ctx.push_thoughts_for_attempt(")
            .expect("пуш мыслей попытки обязан вызываться в цикле прогона");
        assert!(
            guard < push,
            "перехват обрыва reasoning (offset {guard}) обязан стоять ДО пуша мыслей \
             (offset {push}) — иначе обрубок отброшенной попытки утечёт в thought и SubCall.thinking"
        );
    }

    /// Структурный страж инверсии условия: `should_push_think_bodies`
    /// возвращает «надо пушить», поэтому вызов в `finish.rs` обязан быть БЕЗ
    /// `!`. Инверсия уже случилась 19.12.2026 и прошла юнит-тесты хелпера:
    /// живой прогон показал «🧹 Phase 2 спасла…» и сразу за ним «💭 Мысль …
    /// (размышление, signal-путь)» — оборванный думатель утёк в чат.
    #[test]
    fn finish_pushes_think_bodies_only_when_helper_says_so() {
        let src = include_str!("../finish.rs");
        assert!(
            src.contains("if should_push_think_bodies("),
            "вызов обязан быть без отрицания: хелпер возвращает «надо пушить»"
        );
        assert!(
            !src.contains("if !should_push_think_bodies("),
            "инверсия условия вернёт утечку оборванных think-тел в чат"
        );
    }

    #[test]
    fn resolve_disable_reasoning_truth_table() {
        // Signal-контракт на ЛОКАЛЬНОМ движке: think отключён — иначе чат-шаблон
        // reasoning-моделей уводит весь грамматически валидный конверт в
        // reasoning_content («думатель без ответа», Ornith 17.10.26).
        assert!(resolve_disable_reasoning(false, false, false, true, false));
        // Облачный signal-агент: НЕ трогаем (native tools, без грамматики).
        assert!(!resolve_disable_reasoning(false, false, false, true, true));
        // Per-agent GBNF: старое правило остаётся на любом движке.
        assert!(resolve_disable_reasoning(false, true, false, false, false));
        assert!(resolve_disable_reasoning(false, true, false, false, true));
        // Явный frontmatter-флаг агента.
        assert!(resolve_disable_reasoning(false, false, true, false, false));
        // Ретрай: поднятый force_no_thinking действует на любой модели.
        assert!(resolve_disable_reasoning(true, false, false, false, false));
        assert!(resolve_disable_reasoning(true, false, false, true, true));
        // Ничего не запрошено — think разрешён (обычные текстовые агенты).
        assert!(!resolve_disable_reasoning(false, false, false, false, false));
    }

    /// Докачка оборванного видимого ответа по MAX_TOKENS — таблица истинности
    /// предиката входа (SSOT). Сопряжённый побочный эффект ветки —
    /// force_no_thinking на докачку: think к этому моменту завершён, повторная
    /// генерация мыслей сжигала ~3/4 бюджета каждой докачки (excel_operator,
    /// лог 03.11.26: 3×(think ~1495 + ответ ~545) из max_gen=2048 — отказ).
    #[test]
    fn cutoff_continuation_conditions_truth_table() {
        // Обрыв посреди данных — докачка.
        assert!(cutoff_continuation_conditions("MAX_TOKENS", false));
        // Обрезано на финальной пунктуации (кейс synthesizer 14.11.26: msg_17
        // оборван на «...желание „закрыться“.») — докачка ОБЯЗАТЕЛЬНА:
        // MAX_TOKENS означает «EOS не испущен», последний символ этого не
        // опровергает. Прежняя строка assert!(!…(MAX_TOKENS, false, true, false))
        // кодифицировала этот баг.
        assert!(cutoff_continuation_conditions("MAX_TOKENS", false));
        // Строго полный JSON (весь текст — JSON либо закрытый ```json-фенс
        // с валидным JSON) — ответ завершён, докачки нет.
        assert!(!cutoff_continuation_conditions("MAX_TOKENS", true));
        // Причина не лимит токенов (стоп-слово/EOS) — другой механизм.
        assert!(!cutoff_continuation_conditions("STOP_WORD", false));
        assert!(!cutoff_continuation_conditions("EOS", false));
    }

    #[test]
    fn starts_with_ellipsis_detects_continuation_artifact() {
        assert!(starts_with_ellipsis(
            "...принятие решений, требующих участия других"
        ));
        assert!(starts_with_ellipsis("…продолжение мыслей после обрыва"));
        assert!(starts_with_ellipsis("   ... ответ с ведущими пробелами"));
        assert!(!starts_with_ellipsis("Начни ответ с первого пункта"));
        assert!(!starts_with_ellipsis(
            "Согласно данным, у вас есть симптомы"
        ));
        assert!(!starts_with_ellipsis(""));
    }

    /// Цикл 1a/1b/1c (спец 18.12.2026, критерий приёмки №4): обрыв внутри
    /// `<think>` у signal-агента на движке с грамматикой → `Break` без докачки
    /// → Phase 2 спасает сигнал, оборванные think-тела не пушатся; при сбое
    /// Phase 2 финальный ответ — `AGENT_ERROR_PREFIX`, а не пустая строка.
    ///
    /// Стенда RunContext в хосте нет (движок с грамматикой — живой
    /// llama-server), поэтому цикл проверяется на уровне чистых решений,
    /// которые он применяет: предикат входа 1b, текст честной ошибки и
    /// решение о допуше think-тел после Phase 2.
    #[test]
    fn signal_think_truncation_cycle_breaks_to_phase2() {
        // 1a: обрыв внутри думателя (незакрытый `<think`, английское слово
        // «thought» в черновике — не повод отключать детект).
        let truncated = "<|channel>response\nОтвет\n<think\nI thought about it";
        assert!(signal_think_truncation_decision(true, true, truncated));
        // Без контракта сигнала / без грамматики / без обрыва — докачка штатная.
        assert!(!signal_think_truncation_decision(false, true, truncated));
        assert!(!signal_think_truncation_decision(true, false, truncated));
        assert!(!signal_think_truncation_decision(true, true, "готовый ответ"));

        // 1b: перед Break выставляется честная ошибка, а не пустая строка.
        let error = signal_think_truncation_error("core_hypothesizer");
        assert!(is_agent_error(&error));
        assert!(!error.trim().is_empty());
        assert!(error.contains("core_hypothesizer"));

        // Симуляция пост-цикловой части без движка: 1b → Phase 2.
        let bodies_pushed = false;
        let signal_saved_before_phase2 = false;

        // Phase 2 спасла сигнал: тела провальной попытки в чат не пушатся.
        let rescued = true;
        assert!(!should_push_think_bodies(
            bodies_pushed,
            signal_saved_before_phase2,
            rescued
        ));

        // Phase 2 не спасла: final_response остаётся ошибкой 1b (не ""),
        // тела попытки пушатся как обычно.
        let not_rescued = false;
        assert!(is_agent_error(&error));
        assert!(should_push_think_bodies(
            bodies_pushed,
            signal_saved_before_phase2,
            not_rescued
        ));

        // Сигнал был доставлен ещё в цикле — это не rescue, тела пушатся.
        assert!(should_push_think_bodies(false, true, true));
        // Тела уже запушены в цикле — повторно не пушим.
        assert!(!should_push_think_bodies(true, false, true));
    }
