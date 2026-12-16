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
