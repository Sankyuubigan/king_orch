//! 🚦 Контракт сигналов emit_signal (SSOT).
//!
//! Единый источник правды для сигналов: файл `signals/root.schema.json` рядом
//! с командами агентов (`agents/<команда>/signals/root.schema.json`). Структура:
//!
//! ```json
//! { "agents": { "<agent_id>": { "key": "<сигнальный key>", "value": { ... JSON Schema value ... } } } }
//! ```
//!
//! Агент, у которого есть контракт, вызывает `emit_signal` как инструмент
//! внутри своего обычного ответа (ОДИН вызов LLM, второго вызова нет).
//! Оркестратор парсит конверт и сохраняет сигнал. Форма конверта:
//! `{"tool":"emit_signal","arguments":{"key":..,"value":..}}; допускается
//! сплющенная форма без обёртки `arguments` — парсер нормализует её.
//! (`$ref` в схемах value не используется — вложенные `$ref` сломаны в
//! llama.cpp, ggml-org/llama.cpp#8073.)

#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
use std::collections::HashMap;
use std::path::Path;
use serde_json::Value;

/// Контракт одного агента: сигнальный ключ + JSON Schema значения.
#[derive(Debug, Clone)]
pub struct SignalContract {
    pub key: String,
    pub value_schema: Value,
}

/// Загружает контракт конкретного агента из `root.schema.json`.
/// Возвращает `None`, если контракта для агента нет или файл отсутствует/битый.
/// Папку `signals` оркестратор берёт РЯДОМ с грамматиками (родитель grammars_dir),
/// чтобы не плодить второй резолвер путей: signals///<папка сигналов> = <grammars>/../signals.
pub fn load_signal_contract(signals_dir: &Path, agent_id: &str) -> Option<SignalContract> {
    let path = signals_dir.join("root.schema.json");
    let text = std::fs::read_to_string(&path).ok()?;
    let root: Value = serde_json::from_str(&text).ok()?;
    let agent = root.get("agents")?.get(agent_id)?;
    let key = agent.get("key")?.as_str()?;
    let value_schema = agent.get("value")?;
    if value_schema.is_object() || value_schema.is_string() {
        Some(SignalContract {
            key: key.to_string(),
            value_schema: value_schema.clone(),
        })
    } else {
        None
    }
}

/// Собирает JSON Schema конверта emit_signal для ПЕРЕДАЧИ движку.
/// Без `$ref` (сломаны в llama.cpp #8073): value-схема встраивается инлайн.
/// Требования движка: `additionalProperties` по умолчанию `false`,
/// `pattern` обязан начинаться `^` и заканчиваться `$`.
#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn build_signal_envelope_schema(contract: &SignalContract) -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "tool": { "type": "string", "const": "emit_signal" },
            "arguments": {
                "type": "object",
                "properties": {
                    "key": { "type": "string", "const": contract.key },
                    "value": contract.value_schema
                },
                "required": ["key", "value"],
                "additionalProperties": false
            }
        },
        "required": ["tool", "arguments"],
        "additionalProperties": false
    })
}

/// Собирает гибридную GBNF-грамматику (Method 3 из docs/gbnf.md):
/// модель ОБЯЗАНА сначала сгенерировать `<think>...</think>` (свободные
/// рассуждения), и ТОЛЬКО ПОТОМ JSON-объект сигнала. Грамматика физически
/// не пустит модель к JSON, пока не встретит `</think>`.
///
/// Формат как в docs/gbnf.md строка 33:
/// ```text
/// root ::= think-block envelope-json (Method 3 из docs/gbnf.md)
/// think-block ::= "<think>" think-char* "</think>" | ""
/// ```
///
/// Размышление здесь **не ограничено** — историческое поведение всех
/// сигнальных агентов. Агент, которому бюджет размышления задан во
/// frontmatter (`think_budget:`), собирает грамматику через
/// [`build_signal_envelope_grammar_with_think_budget`].
#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn build_signal_envelope_grammar(contract: &SignalContract) -> String {
    build_signal_envelope_grammar_with_think_budget(contract, None)
}

/// Гибридная грамматика конверта с **границей размышления**.
///
/// # Зачем граница (измерено, `tasks/09.10.26 …md` §7)
///
/// `think-block ::= "<think>" think-char* "</think>"` не ограничивает длину
/// размышления, поэтому модель, ушедшая в длинный разбор, выжигает весь
/// `n_predict` в think и **JSON-фаза становится недостижимой**: конверта нет,
/// сигнала нет, воронка останавливается. На 63 кейсах это воспроизвелось
/// на `somatic_throat_fever` (слой 1, 2048 токенов размышления, 0 символов
/// ответа) — механический отказ, а не качество модели.
///
/// Граница зашивается в ФОРМАТ, а не в `max_tokens` и не в ретрай
/// (AGENTS.md §00.2): после неё грамматика принудительно закрывает `</think>`,
/// поэтому JSON-фаза структурно достижима всегда. Число символов — то же, что
/// у измеренного контракта вердиктов
/// ([`verdict_contract::DEFAULT_THINK_BUDGET_CHARS`], свип 500 / 1200 / без
/// потолка: 73.9% / **74.8%** / 73.9% при хвосте 121 с против 11.9 с).
///
/// Тело слота — правило `think-char` (SSOT в плагине, `THINK_BODY_RULE`),
/// С переносами строк (решение владельца 31.10.2026): черновики по элементам
/// модель пишет списками («Элемент 3: … → false»), и запрет `\n` вынуждал её
/// в одну длинную строку, ухудшая читаемость отчёта. С 02.11.2026 тело
/// разрешает и «<» (стрелки, сравнения): запрещена только закрывающая
/// последовательность `</think` — раньше попытка модели написать «<»
/// маскировала все продолжения, и единственным валидным «<»-ходом был
/// преждевременный `</think>` (обрыв мысли посреди слова, кейс валидатора
/// 02.11.26: 7 из 9 слотов оборвались на строке «- Сверка…»).
/// Гибридная грамматика конверта сигнала: **свой черновик на каждый элемент**.
///
/// # Что изменилось и почему
///
/// Раньше на слой был ОДИН черновик на все его элементы (`think-block`,
/// слои `validator_surface` / `validator_facade` — по четыре элемента на один
/// блок). Модель писала один проход по четырём элементам сразу, и на замере
/// 11.10.26 элементы 6 («Триггер») и 8 («Иллюзии») не двигались ни при какой
/// правке формулировок: 19 и 13 промахов соответственно. Гипотеза в том, что
/// делить один черновик — значит отдавать четверть внимания каждому элементу.
///
/// Теперь число черновиков равно числу обязательных полей контракта, то есть
/// числу элементов в слое. Оно НЕ задаётся руками: считается из контракта,
/// поэтому слой и его контракт не могут разойтись (SSOT).
///
/// # Про потолок
///
/// `think_budget_chars = None` — черновик не ограничен грамматикой, бюджет
/// задаёт движок (`max_gen_tokens` из конфига пользователя). Это осознанный
/// выбор замера: 1400 символов в заголовках агентов брались из свипа на
/// gemma-4-12B для ОДНОГО черновика (`tasks/02.10.26 …md`, строка 237) и к
/// этой конфигурации отношения не имели.
/// Базовые JSON-правила сигнальных грамматик — общие для конвертного пути и
/// Phase-2 JSON-only. Строковые правила (json-string/string-char/escape) —
/// канонический блок ПЛАГИНА ([`crate::infra::strict_json_string_rules`]):
/// raw «<» в строковых значениях запрещён — think-модель может открыть
/// `<think>` внутри значения, сервер держит дельты до его закрытия
/// (llama.cpp#15000) — «0 токенов, MAX_TOKENS» (лог юзера 01.11.26);
/// легитимный «<» — как escape `\u003c`. Копий строковых правил в хосте нет
/// (SSOT в плагине); число-правила и `bool` (алиас json-bool, на который
/// ссылаются value-грамматики) — локальный поднабор, единственный в файле.
fn json_value_rules() -> String {
    format!(
        "{}{}",
        crate::infra::strict_json_string_rules(),
        concat!(
            "json-number ::= \"-\"? (\"0\" | [1-9] [0-9]*) (\".\" [0-9]+)? ([eE] [-+]? [0-9]+)?\n",
            "json-bool ::= \"true\" | \"false\"\n",
            "bool ::= \"true\" | \"false\"\n",
        )
    )
}

pub fn build_signal_envelope_grammar_with_think_budget(
    contract: &SignalContract,
    think_budget_chars: Option<usize>,
) -> String {
    let schema = &contract.value_schema;

    // Правило пробелов (ограниченное, как в официальном конвертере llama.cpp)
    let sp = "sp ::= \" \" | \"\\n\" [ \\t]{0,4}";

    // Базовые JSON-правила (строковые — канонический блок плагина; их же
    // добирает Вариант B для финальных слотов без enum)
    let json_rules = json_value_rules();

    // Генерируем value-грамматику в зависимости от типа контракта
    let value_grammar = build_value_grammar(schema);

    // Число слотов отчёта контракта; минимум ОДИН — слот обязан существовать у
    // любого контракта (инвариант draft_count_for_contract): enum/строковые/
    // pattern-схемы не имеют `required`, и draft{0} структурно убивал отчёт
    // агента — модель шла сразу в конверт (кейс soma_translator,
    // tasks/27.10.26 draft0). В неслотовом пути (единственном, где `drafts`
    // используется ниже) оно равно 1; слотовый путь уходит в ранний возврат
    // ниже со своим форматом.
    let drafts = draft_count_for_contract(schema);
    let draft_rule = match think_budget_chars {
        None => "draft ::= \"<think>\" think-char* \"</think>\"".to_string(),
        // Звеньями ≤ потолка движка: `{0,N}` при N > 2000 движок молча
        // превращает в `{0,}` (плагин, `GRAMMAR_MAX_REPETITION`) — потолок
        // обязан эмититься так, чтобы движок его сохранил.
        Some(budget) => format!(
            "draft ::= \"<think>\" {} \"</think>\"",
            crate::infra::bounded_repeat("think-char", 0, budget)
        ),
    };
    // Тело слота теряет нулевую альтернативу (решение владельца 01.11.2026,
    // Вариант A; MIN и гейты зафиксированы ДО прогона в план-файле): в батче
    // 04-23-37 дум-слот был пустым у ВСЕХ моделей (слот = «метка + мгновенный
    // конверт»), вердикт угадывался из вступления. Минимум содержания — форма
    // выхода, а не подсказка: «пустой слот» становится невозможным по
    // грамматике. Think-литералы из исходного правила ниже НЕ пересобираются
    // руками (правило чаннель-глитча, handoff §1): правится только класс с
    // квантификатором по ASCII-якорю.
    let draft_rule = with_slot_min_body(&draft_rule, slot_min_chars(think_budget_chars));

    // ── Вариант B (слотовые вердикты): ОДИН общий think-блок + слоты вердиктов ──
    // Формат (ТЗ спеца 19.12.2026, R5): `<think> одно рассуждение по всем
    // элементам </think> "Element 1: " "e1": true|false "e1_text": "…"
    // "Element 2: " …`. Прежде дум-тело было у КАЖДОГО слота (9 мини-draft по
    // 350 симв. у валидатора): потолок слота резал мысль посреди слова на
    // каждом элементе, простой элемент тратил потолок впустую, сложному не
    // хватало. В общем блоке место между элементами делит сама модель; потолок
    // один — авто-расчёт от бюджетов движка (резерв конверта —
    // [`contract_envelope_tokens`], число дум-блоков — [`think_slot_count`]).
    // Обязательность мысли сохраняет минимум содержания ([`with_slot_min_body`]),
    // вердикт по-прежнему выносится ПОСЛЕ размышления, и канал «заполнить слоты
    // декоративно и угадать всё в конце» закрыт грамматически; значение сигнала
    // собирается из слотов единственным парсером ([`assemble_slot_signal_value`],
    // SSOT: один источник вердикта).
    // Вердикт генерируется СРАЗУ за меткой своего слота. После e-слотов
    // допустимы ФИНАЛЬНЫЕ слоты (напр. `target` у валидатора); собственного
    // дум-тела у них нет — ни у enum (выбор литерала принимается в общем
    // блоке), ни у свободной строки (вердикт-текст, а не выбор). Неслотовая
    // схема (см. [`slot_verdict_plan`]) тихо падает в обычный конвертный путь
    // ниже.
    if let Some(plan) = slot_verdict_plan(schema) {
        let mut rule = String::from("root ::= drafts-block\ndrafts-block ::= draft");
        for k in 1..=plan.e_slots.len() {
            rule.push_str(&format!(" sp slot-{k}"));
        }
        for t in 0..plan.trailing.len() {
            rule.push_str(&format!(" sp trail-{t}"));
        }
        // Общий think-блок — то же правило `draft`, что у конвертного пути
        // (потолок звеньями ≤ лимита движка, минимум содержания).
        rule.push('\n');
        rule.push_str(&draft_rule);
        let mut needs_string_rules = false;
        for (spec, idx) in plan.e_slots.iter().zip(1..=plan.e_slots.len()) {
            // Литерал вердикта собран так, чтобы кавычки внутри него остались
            // экранированными В ГРАММАТИКЕ (форма `\"e1\": `), — как и все
            // кавычки-литералы этого файла.
            match spec {
                SlotSpec::Bool { label, key } => {
                    rule.push_str(&format!(
                        "\nslot-{idx} ::= \"{label}\" \"\\\"{key}\\\": \" bool"
                    ));
                }
                SlotSpec::Union { label, key, .. } => {
                    needs_string_rules = true;
                    rule.push_str(&format!(
                        "\nslot-{idx} ::= \"{label}\" \"\\\"{key}\\\": \" verdict-value-{idx}"
                    ));
                }
                SlotSpec::Pair { label, bool_key, text_key, .. } => {
                    // Пара (план спеца 13.11.2026): канал решения — ЛИТЕРАЛ
                    // bool (true|false грамматикой), текст — отдельная строка
                    // с потолком схемы; при false текст пустой (minLength 0),
                    // заглушка-строка структурно безвредна (§00.2).
                    needs_string_rules = true;
                    rule.push_str(&format!(
                        "\nslot-{idx} ::= \"{label}\" \"\\\"{bool_key}\\\": \" bool sp \"\\\"{text_key}\\\": \" pair-text-{idx}"
                    ));
                }
            }
        }
        let mut trailing_extra_rules: Vec<String> = Vec::new();
        for (idx, (label, key)) in plan.trailing.iter().enumerate() {
            // Значение финального слота — единый транслятор Schema→GBNF
            // (SSOT): enum и свободная строка защищены схемой (minLength/
            // maxLength → string-char{1, 160}).
            let prop_schema = schema.get("properties").and_then(|p| p.get(key.as_str()));
            let (value_rule, value_needs_strings) = match prop_schema {
                Some(ps) => build_schema_value_rule(
                    &format!("trail-{}-value", idx),
                    ps,
                    &mut trailing_extra_rules,
                ),
                None => ("json-string".to_string(), true),
            };
            if value_needs_strings {
                needs_string_rules = true;
            }
            rule.push_str(&format!(
                "\ntrail-{} ::= \"{}\" \"\\\"{}\\\": \" {}",
                idx, label, key, value_rule
            ));
        }
        for extra in &trailing_extra_rules {
            rule.push('\n');
            rule.push_str(extra);
        }
        rule.push_str(&format!(
            "\n{}\n{}\n{}",
            sp,
            crate::infra::THINK_BODY_RULE,
            "bool ::= \"true\" | \"false\""
        ));
        // Вердикт-тексты (05.11.2026): строка union-поля ограничена maxLength
        // СХЕМЫ (бюджет конверта зашит в формат, §00.2), класс символов —
        // канонический `string-char` плагина (raw «<» запрещён — легитимный
        // «<» выпускается как `\u003c` и декодируется сборке); альтернатива
        // `false` — при непрошедшем критерии элемента. Текст ПАРЫ (план спеца
        // 13.11.2026) — та же строка с потолком, но БЕЗ альтернативы false:
        // пустота выражается пустой строкой (minLength 0 схемы) — {0,cap}.
        for (spec, idx) in plan.e_slots.iter().zip(1..=plan.e_slots.len()) {
            match spec {
                SlotSpec::Union { max_chars, .. } => {
                    rule.push_str(&format!(
                        "\nverdict-value-{idx} ::= verdict-string-{idx} | \"false\"\n\
                         verdict-string-{idx} ::= \"\\\"\" string-char{{1,{max_chars}}} \"\\\"\"",
                    ));
                }
                SlotSpec::Pair { max_chars, .. } => {
                    rule.push_str(&format!(
                        "\npair-text-{idx} ::= \"\\\"\" string-char{{0,{max_chars}}} \"\\\"\"",
                    ));
                }
                SlotSpec::Bool { .. } => {}
            }
        }

        if needs_string_rules {
            rule.push('\n');
            rule.push_str(&crate::infra::strict_json_string_rules());
        }
        return rule;
    }

    // Неслотовый путь (слотовые контракты ушли ранним return выше): ровно
    // `drafts` черновиков подряд, для неслотовых drafts == 1 (Задача 3).
    // Мёртвая якорная ветка `slot_anchor_labels` здесь недостижима —
    // `slot_anchor_labels` требует `slot_verdict_plan(schema).is_some()`,
    // а именно сюда ветка уже вернулась выше; функция сохранена для
    // диагностики (orchestrator/mod.rs) и тестов.
    let drafts_rule = format!("drafts-block ::= draft{{{}}}", drafts);
    // Экранированный ключ `"value"` внутри грамматики. Вынесен отдельно
    // намеренно: в строке формата это `\"\\\"value\\\"\"`, и одна лишняя
    // `\"` здесь молча ломает разбор грамматики движком (`failed to parse
    // grammar`), не ломая при этом тесты Rust.
    let quoted_value_key = "\"\\\"value\\\"\"";
    let think_body_rule = crate::infra::THINK_BODY_RULE;

    format!(
        "root ::= drafts-block envelope-json\n\
         {drafts_rule}\n\
         {draft_rule}\n\
         \n\
         {think_body_rule}\n\
         envelope-json ::= \"{{\" sp tool-field \",\" sp arguments-field sp \"}}\"\n\
         tool-field ::= \"\\\"tool\\\"\" sp \":\" sp \"\\\"emit_signal\\\"\"\n\
         arguments-field ::= \"\\\"arguments\\\"\" sp \":\" sp arguments-json\n\
         arguments-json ::= \"{{\" sp key-field \",\" sp {quoted_value_key} sp \":\" sp value-field sp \"}}\"\n\
         key-field ::= \"\\\"key\\\"\" sp \":\" sp \"\\\"{}\\\"\"\n\
         {}\n\
         {}\n\
         {}",
        contract.key,
        value_grammar,
        sp,
        json_rules,
    )
}

/// Сколько обязательных полей у схемы контракта (длина массива `required`).
/// Число черновиков для грамматики считает `draft_count_for_contract` —
/// оно не может быть нулевым независимо от формы контракта.
pub fn required_field_count(schema: &serde_json::Value) -> usize {
    schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.len())
        .unwrap_or(0)
}

/// Число черновиков (слотов отчёта) для контракта.
///
/// Инвариант ≥ 1: слот отчёта обязан существовать у ЛЮБОГО контракта.
/// Enum/строковые/pattern-схемы (`focus_keeper`, `destructor_detector`)
/// не имеют массива `required` — раньше это давало
/// `draft{0}`: грамматика не оставляла выхода для анализа, модель шла сразу
/// в конверт, отчёт агента был пуст (регрессия 93e30c7, 13.10.26).
///
/// Слотовые контракты (Вариант B, [`slot_verdict_plan`] — валидатор и его
/// слои) сохраняют число required-полей: это число СЛОТОВ ВЕРДИКТА (на каждый
/// элемент чеклиста — метка + вердикт), а дум-блок у них один общий
/// ([`think_slot_count`]); грамматику ведёт ранний возврат слотового пути.
/// Все прочие (неслотовые) контракты получают ровно ОДИН черновик: одно
/// связное рассуждение на весь конверт. Прежнее «N черновиков без якорей» для
/// object-контрактов (напр. `core_hypothesizer` — 5) заставляло модель
/// переписывать один и тот же анализ N раз подряд под потолком слота
/// (сессии 1797240596280/1797219662372: 5× дубль, обрыв посреди слова) —
/// ТЗ спеца, Задача 3.
pub fn draft_count_for_contract(schema: &serde_json::Value) -> usize {
    if slot_verdict_plan(schema).is_some() {
        required_field_count(schema).max(1)
    } else {
        1
    }
}

/// Число ДУМ-блоков (think-блоков) в грамматике контракта — всегда ОДИН.
///
/// Слотовый контракт (Вариант B) несёт один общий think-блок ПЕРЕД слотами
/// вердиктов (ТЗ спеца 19.12.2026, R5). Прежде дум-тело было у каждого
/// e-слота (и у финальных слотов с enum — требование владельца 11.11.2026
/// «у floor-типов обязательно должны быть мысли»): 9 мини-draft по 350 симв.
/// у валидатора резали мысль посреди слова на КАЖДОМ элементе, простой
/// элемент тратил потолок впустую, сложному не хватало. В общем блоке место
/// между элементами делит сама модель; обязательность мысли сохраняет
/// минимум содержания ([`with_slot_min_body`]), и вердикт (в т.ч. выбор
/// литерала enum-слота) по-прежнему идёт ПОСЛЕ размышления. Функция —
/// единственная точка, из которой авто-потолок узнаёт число дум-блоков
/// (`compute_signal_think_budget`): делить бюджет на число слотов больше
/// нельзя — у слотов дум-тел нет.
pub fn think_slot_count(schema: &serde_json::Value) -> usize {
    if slot_verdict_plan(schema).is_some() {
        1
    } else {
        draft_count_for_contract(schema)
    }
}

/// Метки якорей слотов вердикта (решение владельца 01.11.2026).
///
/// Возвращает `Some(метки)` только для слотового контракта
/// ([`slot_verdict_plan`]): слот вердикта k обязан начаться с
/// `Element <N>: `, где N — номер из имени e-поля (слои воронки наследуют
/// те же якоря: у `validator_surface` required = e1,e2,e6,e7 → слоты
/// Element 1/2/6/7). Финальные слоты (напр. `target`) в списке якорей НЕ
/// участвуют — у валидатора (9 пар + 1 финальный) якорей 9 при 19
/// required-полей. Поля другого вида (`idol`, enum-строки, pattern) —
/// прежний свободный черновик (`None`): им текстуальный якорь не
/// соответствует по смыслу.
///
/// `drafts` — число required-полей схемы ([`draft_count_for_contract`]);
/// якоря выдаются, только если план схемы расходует ровно столько полей
/// (пара занимает ДВА — bool + text, одиночный e-слот — одно).
pub fn slot_anchor_labels(schema: &serde_json::Value, drafts: usize) -> Option<Vec<String>> {
    let plan = slot_verdict_plan(schema)?;
    let draft_units: usize = plan
        .e_slots
        .iter()
        .map(|spec| match spec {
            SlotSpec::Pair { .. } => 2,
            _ => 1,
        })
        .sum();
    if draft_units + plan.trailing.len() != drafts {
        return None;
    }
    Some(plan
        .e_slots
        .into_iter()
        .map(|spec| spec.label().to_string())
        .collect())
}

/// Форма e-поля схемы: булев вердикт или вердикт-текст — union
/// `anyOf: [string{1..maxLength}, const false]` (05.11.2026: слот пишет,
/// ЧТО именно определено, 1-2 предложения; `false` остаётся при непрошедшем
/// критерии). Без `maxLength` у строковой ветки форма не ограничена схемой —
/// план не строится (честное падение в конвертный путь), а не безлимит.
#[derive(Debug, PartialEq)]
enum EFieldKind {
    Bool,
    Union { max_chars: usize },
}

fn e_field_kind(prop: &Value) -> Option<EFieldKind> {
    if prop.get("type").and_then(Value::as_str) == Some("boolean") {
        return Some(EFieldKind::Bool);
    }
    let variants = prop.get("anyOf")?.as_array()?;
    let mut has_string = false;
    let mut has_false = false;
    let mut max_chars = None;
    for v in variants {
        if v.get("const").and_then(Value::as_bool) == Some(false) {
            has_false = true;
        } else if v.get("type").and_then(Value::as_str) == Some("string") {
            has_string = true;
            max_chars = v.get("maxLength").and_then(Value::as_u64);
        }
    }
    match (has_string, has_false, max_chars) {
        (true, true, Some(n)) if n > 0 => Some(EFieldKind::Union {
            max_chars: n as usize,
        }),
        _ => None,
    }
}

/// Форма слота вердикта e-вида (Вариант B).
#[derive(Debug, PartialEq)]
enum SlotSpec {
    /// Один булев e-слот (эксперименты `validator_flat`/`surface`/`facade`/
    /// `core` и пробы воронки): вердикт — литерал `true|false`.
    Bool { label: String, key: String },
    /// Один union e-слот (пробы/исторические контракты): вердикт-текст до
    /// `max_chars` символов ИЛИ `false` — одним полем (`anyOf [string, false]`).
    Union { label: String, key: String, max_chars: usize },
    /// Пара боевого валидатора (13.11.2026, план спеца): булев канал решения
    /// `bool_key` (`"eN": true|false`) + текстовый канал `text_key`
    /// (`"eN_text": "…"`, строка 0..`max_chars`; пустая строка = «нет текста»).
    /// Разделение доказанности и текста: заглушка в тексте безвредна — гейтится
    /// только булев канал; minLength:1 у текста запрещён (принуждал бы заглушки).
    Pair { label: String, bool_key: String, text_key: String, max_chars: usize },
}

impl SlotSpec {
    fn label(&self) -> &str {
        match self {
            SlotSpec::Bool { label, .. }
            | SlotSpec::Union { label, .. }
            | SlotSpec::Pair { label, .. } => label,
        }
    }
}

/// План слотовых вердиктов (Вариант B): слоты вердиктов по e-элементам
/// плюс опциональные финальные строковые слоты; дум-тело одно общее
/// перед всеми слотами ([`think_slot_count`]).
struct SlotPlan {
    /// Слоты вердикта по одному на обязательный e-элемент (форма — [`SlotSpec`]).
    e_slots: Vec<SlotSpec>,
    /// (человеческая метка `Pattern vector: `, ключ `pattern_vector`) — финальные
    /// строковые слоты.
    trailing: Vec<(String, String)>,
}

/// План слотов для схемы контракта — общая основа якорей слотов, Варианта B
/// (вердикт внутри слота) и сборки значения. План существует только если:
/// - `required` непуст, а поля контракта есть в `properties`;
/// - e-поля (`e<N>`: булевы, вердикт-тексты [`EFieldKind`] или ПАРЫ
///   `eN` boolean + `eN_text` string — [`SlotSpec`]) идут ПЕРВЫМИ,
///   без перемешивания со строковыми;
/// - после них — финальные поля типа string (`pattern_vector`/`target`
///   у валидатора);
/// - хотя бы одно e-поле есть (иначе контракт не слотовый).
///
/// Ключ вердикта слота k — само имя k-го e-поля (SSOT: и якорь, и
/// вердикт происходят из одного списка `required`, дублей нет).
fn slot_verdict_plan(schema: &serde_json::Value) -> Option<SlotPlan> {
    let required = schema.get("required")?.as_array()?;
    if required.is_empty() {
        return None;
    }
    let props = schema.get("properties")?;
    let mut e_slots: Vec<SlotSpec> = Vec::new();
    let mut trailing: Vec<(String, String)> = Vec::new();
    // Текстовый канал пары, поглощённый предыдущим e-слотом (`e1_text` после
    // `e1` не является самостоятельным e-слотом: у него нет якоря Element N).
    let mut consumed_pair_text: Option<String> = None;
    for (idx, field) in required.iter().enumerate() {
        let name = field.as_str()?;
        if consumed_pair_text.as_deref() == Some(name) {
            consumed_pair_text = None;
            continue;
        }
        let prop = props.get(name)?;
        if trailing.is_empty() && name.starts_with('e') {
            // e-слот: имя = ровно "e" + цифры (дублируют якорь Element N).
            let digits: String = name.chars().filter(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() || digits.len() != name.chars().count().saturating_sub(1) {
                return None;
            }
            let label = format!("Element {}: ", digits);
            // Пара боевого валидатора (13.11.2026): `eN` boolean + `eN_text`
            // string с maxLength. minLength:1 у текста НЕ включается в план —
            // он принуждал бы заглушки при eN=false (план спеца, шаг 2).
            let pair_spec = required
                .get(idx + 1)
                .and_then(Value::as_str)
                .filter(|next| next == &format!("{name}_text"))
                .and_then(|text_name| {
                    let text_prop = props.get(text_name)?;
                    if prop.get("type").and_then(Value::as_str) == Some("boolean")
                        && text_prop.get("type").and_then(Value::as_str) == Some("string")
                    {
                        text_prop
                            .get("maxLength")
                            .and_then(Value::as_u64)
                            .filter(|cap| *cap > 0)
                            .map(|cap| SlotSpec::Pair {
                                label: label.clone(),
                                bool_key: name.to_string(),
                                text_key: text_name.to_string(),
                                max_chars: cap as usize,
                            })
                    } else {
                        None
                    }
                });
            if let Some(spec) = pair_spec {
                if let SlotSpec::Pair { text_key, .. } = &spec {
                    consumed_pair_text = Some(text_key.clone());
                }
                e_slots.push(spec);
                continue;
            }
            // Одиночные формы: булев или вердикт-текст (union string|false);
            // прочая форма — не слотовый план.
            let kind = e_field_kind(prop);
            match kind {
                Some(EFieldKind::Bool) => {
                    e_slots.push(SlotSpec::Bool { label, key: name.to_string() });
                }
                Some(EFieldKind::Union { max_chars }) => {
                    e_slots.push(SlotSpec::Union { label, key: name.to_string(), max_chars });
                }
                None => return None,
            }
        } else {
            // Финальный слот: только string-поля ПОСЛЕ всех e-полей. Не-e
            // boolean (или e-поле после строкового) — не слотовый план.
            if prop.get("type").and_then(Value::as_str) != Some("string") {
                return None;
            }
            trailing.push((slot_label_for_field(name), name.to_string()));
        }
    }
    if e_slots.is_empty() {
        return None;
    }
    Some(SlotPlan { e_slots, trailing })
}

/// Человеческая метка финального слота из имени поля: `floor0_type` →
/// `Floor0 type: ` (первая буква всей метки заглавная, подчёркивания —
/// пробелами).
fn slot_label_for_field(name: &str) -> String {
    let mut label = name
        .split('_')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    // Заглавная — только первая буква всей метки (`Floor0 type`, а не
    // `Floor0 Type`): грамматика, якорь парсера и промпт держат один литерал.
    // Инплейс по ASCII (имена полей — snake_case); не-ASCII и пустая строка
    // get_mut(0..1) вернёт None — метка останется как есть, без паники.
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    label.push_str(": ");
    label
}

/// Является ли контракт контрактом **слотовых вердиктов** (Вариант B):
/// e-поля (булевы или вердикт-тексты; вердикты ВНУТРИ think-слотов, конверт
/// булей не существует) плюс допустимые финальные строковые слоты (напр.
/// `floor0_type`). Форму задаёт [`slot_verdict_plan`] — единственный источник
/// этой классификации.
pub fn is_slot_verdict_contract(schema: &serde_json::Value) -> bool {
    slot_verdict_plan(schema).is_some()
}

/// Облачный промпт-блок сигнала — SSOT root.schema.json.
///
/// Облачные модели не поддерживают локальные грамматики, поэтому форма сигнала
/// задаётся промпт-блоком, собранным ИЗ КОНТРАКТА (`root.schema.json`), а не из
/// `.md` агента: обычный контракт — конверт `emit_signal` с ключом и value-схемой
/// (enum-строки, поля объекта); слотовый контракт (Вариант B) — слотовые
/// вердикты, которые собирает [`assemble_slot_signal_value`]. Механику вызова
/// `.md` агента не дублирует (правило развода — `docs/AGENT_CREATION_GUIDE.md`).
pub fn build_cloud_signal_prompt_block(contract: &SignalContract) -> String {
    let schema = &contract.value_schema;

    if let Some(plan) = slot_verdict_plan(schema) {
        // ── Слотовый контракт (Вариант B): вердикты в слотах, конверта нет ──
        // Формат тот же, что диктует локальная грамматика ([`build_signal_envelope_grammar_with_think_budget`]):
        // одно общее размышление, затем слоты «метка + вердикт». Блок — SSOT и для
        // guard-подсказки ретрая: учить модель иному порядку нельзя.
        let mut block = String::from(
            "[ТРЕБОВАНИЕ СИГНАЛА (CLOUD MODEL)]\n\
             Ты — сигнальный агент. Облачные модели не поддерживают локальные грамматики, \
             поэтому твой ответ обязан закончиться слотовыми вердиктами в строгом формате — \
             сигнал соберётся из слотов автоматически, инструмент emit_signal вызывать НЕ нужно:\n\
             - Сначала ОДНО общее размышление по всем элементам подряд.\n\
             - Затем подряд вердикты слотов; размышлений между слотами не нужно:\n",
        );
        for spec in &plan.e_slots {
            match spec {
                SlotSpec::Bool { label, key } => {
                    block.push_str(&format!(
                        "- строка-якорь `{label}`, сразу вердикт `\"{key}\": true` или `\"{key}\": false`.\n"
                    ));
                }
                SlotSpec::Union { label, key, max_chars } => {
                    block.push_str(&format!(
                        "- строка-якорь `{label}`, сразу вердикт `\"{key}\": \"вердикт: что именно определено (до {max_chars} символов)\"` или `\"{key}\": false`.\n"
                    ));
                }
                SlotSpec::Pair { label, bool_key, text_key, max_chars } => {
                    block.push_str(&format!(
                        "- строка-якорь `{label}`, сразу вердикт `\"{bool_key}\": true` или `\"{bool_key}\": false`, \
                         сразу за ним `\"{text_key}\": \"суть элемента словами пользователя (до {max_chars} символов); \
                         ПУСТАЯ строка при {bool_key}=false\".\n"
                    ));
                }
            }
        }
        for (label, key) in &plan.trailing {
            let enum_note = schema
                .get("properties")
                .and_then(|p| p.get(key.as_str()))
                .and_then(|ps| ps.get("enum"))
                .and_then(Value::as_array)
                .map(|vals| {
                    let list = vals
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|v| format!("\"{v}\""))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(" (одно из: {list})")
                });
            if let Some(note) = enum_note {
                // Выбор из enum — решение: слот обязан иметь размышление
                // (зеркало локальной грамматики, решение владельца 11.11.2026).
                block.push_str(&format!(
                    "- строка-якорь `{label}`, затем размышление, затем вердикт `\"{key}\": \"…\"{note}.\n"
                ));
            } else {
                block.push_str(&format!(
                    "- финальный слот БЕЗ размышления: `{label}` сразу `\"{key}\": \"…\".\n"
                ));
            }
        }
        block.push_str(
            "Без слотовых вердиктов сигнал не соберётся, и работа графа будет остановлена с ошибкой.",
        );
        return block;
    }

    // ── Обычный контракт: конверт emit_signal ──
    let mut block = String::from(
        "[ТРЕБОВАНИЕ СИГНАЛА (CLOUD MODEL)]\n\
         Ты — сигнальный агент. Поскольку облачные модели не поддерживают локальные грамматики, \
         в конце своего ответа (после всего разбора) ты ОБЯЗАН вернуть точный JSON-вызов \
         инструмента emit_signal:\n```json\n",
    );
    block.push_str("{\n  \"tool\": \"emit_signal\",\n  \"arguments\": {\n    \"key\": \"");
    block.push_str(&contract.key);
    block.push_str(
        "\",\n    \"value\": <значение по схеме ниже>\n  }\n}\n```\n",
    );
    block.push_str(&describe_value_schema(schema));
    block.push_str("\nБез этого сигнала работа графа будет остановлена с ошибкой.");
    block
}

/// Компактное описание вложенной схемы поля (items массива или вложенный
/// object) для промпт-блоков (локальный и облачный): enum, границы длины,
/// поля объекта с обязательностью и `description` (SSOT — root.schema.json).
fn describe_nested_schema(schema: &Value) -> String {
    let desc_note = |vs: &Value| -> String {
        vs.get("description")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
            .map(|d| format!(" — {d}"))
            .unwrap_or_default()
    };
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            let required: Vec<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let Some(props) = schema.get("properties").and_then(Value::as_object) else {
                return format!("JSON-объект{}", desc_note(schema));
            };
            let mut ordered: Vec<&String> = Vec::new();
            for k in &required {
                if let Some(pk) = props.keys().find(|x| x.as_str() == *k) {
                    if !ordered.contains(&pk) {
                        ordered.push(pk);
                    }
                }
            }
            for pk in props.keys() {
                if !ordered.contains(&pk) {
                    ordered.push(pk);
                }
            }
            let parts: Vec<String> = ordered
                .iter()
                .map(|k| {
                    let ps = &props[*k];
                    let req = if required.contains(&k.as_str()) {
                        " [ОБЯЗАТЕЛЬНО]"
                    } else {
                        ""
                    };
                    format!(
                        "\"{k}\": {}{req}{}",
                        describe_nested_schema(ps),
                        desc_note(ps)
                    )
                })
                .collect();
            format!("объект {{ {} }}", parts.join("; "))
        }
        Some("array") => {
            let item = schema
                .get("items")
                .map(describe_nested_schema)
                .unwrap_or_else(|| "любое значение".to_string());
            let bounds = match (
                schema.get("minItems").and_then(Value::as_u64),
                schema.get("maxItems").and_then(Value::as_u64),
            ) {
                (Some(min), Some(max)) => format!(" от {min} до {max} эл."),
                (None, Some(max)) => format!(" до {max} эл."),
                (Some(min), None) if min > 0 => format!(" от {min} эл."),
                _ => String::new(),
            };
            format!("массив{bounds}, элементы — {}{}", item, desc_note(schema))
        }
        Some("string") => match schema.get("enum").and_then(Value::as_array) {
            Some(vals) if !vals.is_empty() => {
                let list = vals
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|v| format!("\"{v}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("одно из: {list}{}", desc_note(schema))
            }
            _ => match schema.get("maxLength").and_then(Value::as_u64) {
                Some(m) => format!("строка до {m} симв.{}", desc_note(schema)),
                None => format!("строка{}", desc_note(schema)),
            },
        },
        Some("boolean") => format!("true|false{}", desc_note(schema)),
        Some("number") | Some("integer") => format!("число{}", desc_note(schema)),
        _ => format!("любое значение{}", desc_note(schema)),
    }
}

/// Компактный блок СЕМАНТИКИ полей сигнала для ЛОКАЛЬНОГО движка (Часть А,
/// 27.12.2026). Локальная hybrid-GBNF принуждает форму конверта/слотов и имена
/// полей, но не несёт смысл значений: `description`, `maxLength`, `enum` из
/// root.schema.json раньше попадали только в облачный блок (`is_cloud`) —
/// локальная модель их не видела (эпистемический разрыв). Здесь только смысл
/// значений (SSOT — root.schema.json), без механики вызова `emit_signal`.
pub fn build_local_signal_semantics_block(contract: &SignalContract) -> String {
    let schema = &contract.value_schema;
    let mut block = String::from(
        "[СЕМАНТИКА ПОЛЕЙ СИГНАЛА]\n\
         Смысл и ограничения значений полей (SSOT — root.schema.json). \
         Форму и доставку сигнала задаёт система; заполняй поля по смыслу ниже:",
    );
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        block.push('\n');
        block.push_str(&describe_value_schema(schema));
        return block;
    }
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (name, ps) in props {
            let (ptype, mut notes) = match e_field_kind(ps) {
                Some(EFieldKind::Union { max_chars }) => (
                    "string|false".to_string(),
                    vec![format!("вердикт-текст до {max_chars} симв. или false")],
                ),
                _ => (
                    ps.get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("any")
                        .to_string(),
                    Vec::new(),
                ),
            };
            if let Some(max_len) = ps.get("maxLength").and_then(Value::as_u64) {
                notes.push(format!("до {max_len} симв."));
            }
            if let Some(vals) = ps.get("enum").and_then(Value::as_array) {
                let list = vals
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|v| format!("\"{v}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                notes.push(format!("одно из: {list}"));
            }
            // Массивы: без описания items локальная модель видела голый
            // `ptype="array"` и не знала структуру элемента (28.12.2026,
            // psychotherapist_v2: claims/hypotheses_updates).
            if ps.get("type").and_then(Value::as_str) == Some("array") {
                let item_desc = ps
                    .get("items")
                    .map(describe_nested_schema)
                    .unwrap_or_else(|| "любое значение".to_string());
                notes.push(format!("элемент — {item_desc}"));
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!("; {}", notes.join("; "))
            };
            let req = if required.contains(&name.as_str()) {
                " [ОБЯЗАТЕЛЬНО]"
            } else {
                ""
            };
            let desc = ps.get("description").and_then(Value::as_str).unwrap_or("");
            block.push_str(&format!("\n- \"{name}\" ({ptype}{notes}){req}"));
            if !desc.is_empty() {
                block.push_str(&format!(" — {desc}"));
            }
        }
    }
    block
}

/// Человекочитаемое описание value-схемы контракта для облачного блока:
/// string-enum — список допустимых строк + `description` из схемы; object —
/// поля с типами/enum/description и отметкой обязательности. SSOT —
/// root.schema.json (смысл значений живёт в схеме, не в .md агента).
fn describe_value_schema(schema: &Value) -> String {
    let desc_note = |ps: &Value| -> String {
        ps.get("description")
            .and_then(Value::as_str)
            .map(|d| format!(" — {d}"))
            .unwrap_or_default()
    };
    match (
        schema.get("type").and_then(Value::as_str),
        schema.get("enum").and_then(Value::as_array),
    ) {
        (Some("string"), Some(vals)) => {
            let list = vals
                .iter()
                .filter_map(Value::as_str)
                .map(|v| format!("\"{v}\""))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Поле `value` — СТРОГО одна из строк: {list}.{}",
                desc_note(schema)
            )
        }
        (Some("object"), _) => {
            let mut s = String::from("Поле `value` — JSON-объект с полями:");
            let required: Vec<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (name, ps) in props {
                    let ptype = match e_field_kind(ps) {
                        Some(EFieldKind::Union { max_chars }) => {
                            format!("вердикт-текст до {max_chars} симв | false")
                        }
                        _ => ps.get("type").and_then(Value::as_str).unwrap_or("any").to_string(),
                    };
                    let enum_note = ps
                        .get("enum")
                        .and_then(Value::as_array)
                        .map(|vals| {
                            let list = vals
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|v| format!("\"{v}\""))
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("; одно из: {list}")
                        })
                        .unwrap_or_default();
                    let req = if required.contains(&name.as_str()) {
                        " [ОБЯЗАТЕЛЬНО]"
                    } else {
                        ""
                    };
                    s.push_str(&format!(
                        "\n  - \"{name}\" ({ptype}{enum_note}){req}{}",
                        desc_note(ps)
                    ));
                    // Массивы: структура элемента обязательна облачной
                    // модели — грамматики нет, значит items описывает
                    // промпт (28.12.2026, psychotherapist_v2).
                    if ps.get("type").and_then(Value::as_str) == Some("array") {
                        let item_desc = ps
                            .get("items")
                            .map(describe_nested_schema)
                            .unwrap_or_else(|| "любое значение".to_string());
                        s.push_str(&format!("\n      элементы — {item_desc}"));
                    }
                }
            }
            s
        }
        (Some("string"), None) => format!("Поле `value` — строка.{}", desc_note(schema)),
        _ => format!(
            "Поле `value` — по JSON-схеме: {}",
            serde_json::to_string(schema).unwrap_or_default()
        ),
    }
}

/// Минимум содержимого ОДНОГО слота отчёта в символах (решение владельца
/// 01.11.2026 — Вариант A): слот «метка + мгновенный конверт» (батч 04-23-37,
/// дум-слои пустые у ВСЕХ моделей, вердикт фактически угадывался из
/// вступления) устраняется ФОРМОЙ, а не подсказкой.
///
/// Формула (зафиксирована ДО прогона в план-файле, не подгоняется):
/// `max(24, потолок/8)`, прижатая к потолку сверху; при потолке < 24 символа
/// минимум физически не входит — он равен потолку и не применяется в
/// [`with_slot_min_body`]. Слот без формального потолка (`None`) получает
/// базовый минимум 24.
pub fn slot_min_chars(think_budget_chars: Option<usize>) -> usize {
    const BASE: usize = 24;
    match think_budget_chars {
        None => BASE,
        Some(budget) => BASE.max(budget / 8).min(budget),
    }
}

/// Вставляет обязательный минимальный прогон содержимого в собранное правило
/// слота: между открывающим литералом и хвостом-потолком.
///
/// Правило приходит собранным (think-литералы уже в нём и здесь их НЕТ в коде —
/// правило чаннель-глитча). Правится ТОЛЬКО первый токен тела `think-char`
/// с его квантификатором, найденный по ASCII-якорю; всё, что в правиле ПОСЛЕ
/// квантификатора (закрывающий think-литерал), переносится как есть:
/// - `think-char*` → `think-char{M} think-char*` — прогон + неограниченный хвост;
/// - `think-char{0,B}` → `think-char{M} think-char{0,B−M}` — прогон + ужатый потолок.
///
/// Отказ от трансформации (правило возвращается как есть): `min_chars == 0`;
/// квантификатор не форма `*`/`{lo,hi}`; потолочная форма `{0,B}` с
/// `M >= B` — нет места под минимум (потолок < 24 симв.).
fn with_slot_min_body(draft_rule: &str, min_chars: usize) -> String {
    if min_chars == 0 {
        return draft_rule.to_string();
    }
    let Some(class_pos) = draft_rule.find("think-char") else {
        return draft_rule.to_string();
    };
    let quant_start = class_pos + "think-char".len();
    let rest = &draft_rule[quant_start..];
    let quant_len = match rest.as_bytes().first() {
        Some(b'*') => 1,
        Some(b'{') => match rest.find('}') {
            Some(close) => close + 1,
            None => return draft_rule.to_string(),
        },
        _ => return draft_rule.to_string(),
    };
    let quant = &rest[..quant_len];
    // Хвост правила ПОСЛЕ квантификатора (закрывающий think-литерал) обязан
    // пережить трансформацию: без него think никогда не закрывается, конверт
    // уходит внутрь незакрытой мысли — отказ «думатель без ответа».
    let remainder = &draft_rule[quant_start + quant_len..];
    let with_min = |tail: &str| {
        let mut out = String::with_capacity(draft_rule.len() + 16);
        out.push_str(&draft_rule[..class_pos]);
        out.push_str("think-char");
        out.push_str(&format!("{{{}}}", min_chars));
        out.push(' ');
        out.push_str(tail);
        out
    };
    if quant == "*" {
        // Неограниченный хвост остаётся как есть.
        return with_min(&draft_rule[class_pos..]);
    }
    let inner = &quant[1..quant.len() - 1];
    let mut parts = inner.splitn(2, ',');
    let lo = parts.next().unwrap_or("").trim();
    let Some(hi_raw) = parts.next() else {
        // {N} — точное число: форма не ожидается в правиле слота, не трогаем.
        return draft_rule.to_string();
    };
    if lo != "0" {
        return draft_rule.to_string();
    }
    let Ok(hi_num) = hi_raw.trim().parse::<usize>() else {
        return draft_rule.to_string();
    };
    if min_chars >= hi_num {
        // Потолок меньше минимума: физически нет места, форма прежняя.
        return draft_rule.to_string();
    }
    with_min(&format!("think-char{{0,{}}}{}", hi_num - min_chars, remainder))
}

/// Константы формулы (`ENVELOPE_TOKENS`, `CHARS_PER_TOKEN`) и сама формула
/// переехали в плагин (`plugin-llama-engine`, `llm_types.rs`) — SSOT
/// авто-потолка think для ВСЕХ JSON-контрактов: signal-агенты (здесь),
/// узел `llm_fact_extractor` (`fact_extractor.rs`), fused-группы
/// (`groups.rs`), вердикт-стенды (`verdict_contract.rs`). До 01.11.2026
/// формула жила только здесь, и потребители, до которых она не доехала,
/// оставались с неограниченным think (лог юзера 01.11.26: экстрактор,
/// 2×400 с в незакрытом `<think>`). Ниже — реэкспорт под прежним именем:
/// боевой путь сигналов и тесты (332/3000) работают без изменений.

/// Граница ОДНОГО черновика: бюджет генерации делится между черновиками слоя,
/// минус резерв под конверт сигнала.
///
/// Вариант для стендов (`reasoning_budget = 0` — движок думу отдельно не капит):
/// частный случай [`auto_think_budget_chars`], оставлен как отдельное имя,
/// чтобы места вызова читались без уточнения про движковый кап.
///
/// Возвращает `None`, если граница выходит нулевой: такой бюджет не способен
/// вместить даже пустой черновик, и молча ставить `Some(0)` значило бы запретить
/// модели размышлять вовсе. Тогда грамматика строится без границы, и отказ
/// приходит из движка, а не из заведомо непроходимого формата.
#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn per_draft_budget_chars(max_gen_tokens: usize, drafts: usize) -> Option<usize> {
    auto_think_budget_chars(max_gen_tokens, 0, drafts)
}

/// Резерв конверта/слотов контракта в ТОКЕНАХ — вход формулы авто-потолка
/// think. До 05.11.2026 резервом служила фиксированная константа
/// ENVELOPE_TOKENS=256; контракт валидатора с вердикт-текстами (9 слотов до
/// 200 симв + target до 160) занимает заметно больше, и фиксированная
/// константа занижала резерв: потолки думы не учитывали место под слоты
/// (механический отказ «дума съела конверт» при заполнении по грамматике).
///
/// Оценка — худший case СЛОТОВОГО контракта: Σ(метка якоря + `"ключ": ` +
/// вердикт максимальной формы) по всем слотам плана плюс структурный запас
/// на разделители; результат в токенах (CHARS_PER_TOKEN). Неслотовый
/// контракт — прежняя константа (поведение без изменений). Формула
/// консервативна в бОльшую сторону — перебор резерва лишь занижает потолок
/// думы (не отказ), недобор создаёт непроходимый формат.
pub fn contract_envelope_tokens(schema: &serde_json::Value) -> usize {
    let Some(plan) = slot_verdict_plan(schema) else {
        // Неслотовый object-контракт — честный резерв по required-полям схемы
        // (ТЗ спеца 19.12.2026, шаг 2); прочие формы (enum-строки, примитивы) —
        // прежняя константа.
        return object_contract_envelope_tokens(schema)
            .unwrap_or(crate::infra::ENVELOPE_TOKENS);
    };
    let mut chars = 128usize; // sp-разделители, кавычки, структурный запас
    for spec in &plan.e_slots {
        chars += spec.label().chars().count();
        match spec {
            SlotSpec::Bool { key, .. } => {
                chars += key.chars().count() + 5; // `"ключ": ` — кавычки, двоеточие, пробел
                chars += 5; // «false»/«true»
            }
            SlotSpec::Union { key, max_chars, .. } => {
                chars += key.chars().count() + 5;
                chars += max_chars + 2; // кавычки вердикт-текста
            }
            SlotSpec::Pair { bool_key, text_key, max_chars, .. } => {
                // Пара: `"bool_key": true/false, ` + `"text_key": ""` (пустая
                // строка — минимальная форма при false, потолок даёт запас).
                chars += bool_key.chars().count() + 5;
                chars += 5; // «false»/«true»
                chars += text_key.chars().count() + 5;
                chars += max_chars + 2; // кавычки текста пары
            }
        }
    }
    for (label, key) in &plan.trailing {
        chars += label.chars().count();
        chars += key.chars().count() + 5;
        // Значение финального слота: enum — самый длинный литерал, свободная
        // строка — maxLength схемы, без него — константа резерва (честный
        // консервативный дефолт для свободных строк без объявленной длины).
        let prop = schema.get("properties").and_then(|p| p.get(key.as_str()));
        let value_cap = prop
            .and_then(|ps| ps.get("enum"))
            .and_then(Value::as_array)
            .map(|vals| {
                vals.iter()
                    .filter_map(Value::as_str)
                    .map(|v| v.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .or_else(|| {
                prop.and_then(|ps| ps.get("maxLength"))
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
            })
            .unwrap_or(crate::infra::ENVELOPE_TOKENS);
        chars += 2 + value_cap;
    }
    (chars / crate::infra::CHARS_PER_TOKEN).max(crate::infra::ENVELOPE_TOKENS)
}

/// Есть ли у схемы слотовый план вердиктов ([`slot_verdict_plan`]) — признак
/// «bounded-контракта» (валидатор и его слои). По нему `agent_run` поднимает
/// эффективный `max_gen_tokens` агента до `резерв конверта + reasoning_budget`
/// (Вариант А, ТЗ спеца 19.12.2026, шаг 1): иначе при конфиге 2048 резерв 1221
/// оставляет думе 827 ток. (1654 симв. на 9 элементов — обрезка посреди слова).
/// Неслотовые контракты (`core_hypothesizer` и пр.) бюджет не поднимают.
pub fn has_slot_verdict_plan(schema: &serde_json::Value) -> bool {
    slot_verdict_plan(schema).is_some()
}

/// Честный резерв конверта для НЕслотового `object`-контракта (ТЗ спеца
/// 19.12.2026, шаг 2): худший размер JSON по `required`-полям схемы — имя
/// ключа + разметка (`"ключ": ` и запятая) + значение максимальной длины:
/// enum — самый длинный литерал, `maxLength` — потолок строки, boolean —
/// «false»; неизвестная/сложная форма поля — консервативная константа
/// `ENVELOPE_TOKENS`. Плоская константа 256 для `core_hypothesizer` занижена:
/// текущая схема (9 required-полей, включая `runner_up_vector_id` и
/// `defense_probe`) даёт 2024 симв. → 1012 ток. (2 симв/ток); при
/// `max_gen_tokens = 2048` на думу остаётся (2048 - 1012) × 2 = 2072 симв.
/// (прежние 796 ток./2504 симв. — устаревшая цифра до роста схемы).
///
/// `None` — схема не является объектом с непустым `required` (строковые enum,
/// примитивы) — для них действует прежняя константа.
fn object_contract_envelope_tokens(schema: &serde_json::Value) -> Option<usize> {
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return None;
    }
    let required = schema.get("required")?.as_array()?;
    if required.is_empty() {
        return None;
    }
    let props = schema.get("properties")?;
    let mut chars = 128usize; // структурный запас: скобки, пробелы, разделители
    for field in required {
        let name = field.as_str()?;
        let prop = props.get(name)?;
        chars += name.chars().count() + 5; // `"ключ": ` — кавычки, двоеточие, пробел
        let value_cap = prop
            .get("enum")
            .and_then(Value::as_array)
            .map(|vals| {
                vals.iter()
                    .filter_map(Value::as_str)
                    .map(|v| v.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .filter(|cap| *cap > 0)
            .or_else(|| match prop.get("type").and_then(Value::as_str) {
                Some("boolean") => Some(5), // «false»/«true»
                Some("number") | Some("integer") => Some(24), // разрядность f64 + знак
                _ => None,
            })
            .or_else(|| {
                prop.get("maxLength")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
            })
            .unwrap_or(crate::infra::ENVELOPE_TOKENS);
        chars += value_cap + 3; // кавычки значения (для строк) + запятая
    }
    Some((chars / crate::infra::CHARS_PER_TOKEN).max(crate::infra::ENVELOPE_TOKENS))
}

/// Авто-потолок ОДНОГО дум-слота для боевого прогона от контракта: формула
/// плагина ([`crate::infra::auto_think_budget_chars_with_envelope`]) от
/// бюджета генерации и РЕЗЕРВА КОНТРАКТА ([`contract_envelope_tokens`]) —
/// место под слоты вычитается из бюджета ДО деления на дум-слоты. Заменяет
/// вызовы `per_draft_budget_chars` там, где есть схема контракта.
#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn contract_think_budget(max_gen_tokens: usize, schema: &serde_json::Value) -> Option<usize> {
    crate::infra::auto_think_budget_chars_with_envelope(
        max_gen_tokens,
        0,
        think_slot_count(schema),
        contract_envelope_tokens(schema),
    )
}

/// Авто-потолок ОДНОГО черновика для боевого прогона (frontmatter агента без
/// `think_budget:`).
///
/// Формула та же, что у [`per_draft_budget_chars`], но от ЭФФЕКТИВНОГО потолка
/// мышления. Причина: у боевого движка два независимых капа думы.
///
/// 1. `--reasoning-budget N` (N > 0) — жёсткий кап СУММАРНОГО размышления в
///    токенах, enforced парсером reasoning на стороне сервера (дума обрывается,
///    когда токены кончились). Измерено на батче 31.10.2026: LFM2.5-8B в
///    валидаторе сжёг 1491 токен из 1500 — граница движка наступила раньше
///    конверта, ответ ушёл в деградирующие ретраи («отвечай СРАЗУ»), вердикт
///    потерял дисциплину цитат.
/// 2. `n_predict = max_gen_tokens` — общий бюджет генерации, покрывающий
///    думу И конверт вместе.
///
/// Потолок черновика обязан укладываться в оба капа: иначе модель, заполнившая
/// черновики до потолка грамматики, структурно не доходит до конверта — тот
/// самый механический отказ, который граница должна была устранить.
/// `reasoning_budget = 0` — флаг не активен (не задан или отключён фолбэком
/// цикла запуска): считаем только от общего бюджета генерации, как стенды.
///
/// Сама формула — в плагине (SSOT, см. комментарий выше); здесь реэкспорт.
pub use crate::infra::auto_think_budget_chars;

/// Phase 2: JSON-only grammar (без think-block).
/// Модель генерирует ТОЛЬКО JSON envelope — никакого think.
/// Основная грамматика Phase 2 двухфазного режима: размышления уже собраны в Phase 1
/// (без грамматики), здесь нужен только строгий конверт сигнала.
pub fn build_signal_envelope_json_only_grammar(contract: &SignalContract) -> String {
    let schema = &contract.value_schema;

    let sp = "sp ::= \" \" | \"\\n\" [ \\t]{0,4}";

    let json_rules = json_value_rules();

    let value_grammar = build_value_grammar(schema);

    format!(
        "root ::= envelope-json\n\
         \n\
         envelope-json ::= \"{{\" sp tool-field \",\" sp arguments-field sp \"}}\"\n\
         tool-field ::= \"\\\"tool\\\"\" sp \":\" sp \"\\\"emit_signal\\\"\"\n\
         arguments-field ::= \"\\\"arguments\\\"\" sp \":\" sp arguments-json\n\
         arguments-json ::= \"{{\" sp key-field \",\" sp \"\\\"value\\\"\" sp \":\" sp value-field sp \"}}\"\n\
         key-field ::= \"\\\"key\\\"\" sp \":\" sp \"\\\"{}\\\"\"\n\
         {}\n\
         {}\n\
         {}",
        contract.key,
        value_grammar,
        sp,
        json_rules,
    )
}

/// GBNF-литерал JSON-строки для значения из схемы (SSOT-экранирование).
/// `serde_json::to_string(s)` даёт JSON-форму; сырой `<` заменяется на
/// `\u003c` (соответствие `strict_json_string_rules`, llama.cpp#15000),
/// затем `\` → `\\` и `"` → `\"` экранируются для внешнего GBNF-литерала.
/// Пример: `"none"` → `"\"none\""`.
fn gbnf_json_string_literal(s: &str) -> String {
    let json = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    let json = json.replace('<', "\\u003c");
    let mut out = String::with_capacity(json.len() + 2);
    out.push('"');
    for ch in json.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Альтернативы одиночного символьного класса `^[...]$` (диапазон `1-9`
/// или список символов) — GBNF-литералы одного символа. `None`, если
/// паттерн не этого вида.
fn single_char_class_alternatives(pat: &str) -> Option<Vec<String>> {
    let inner = pat.strip_prefix('^')?.strip_suffix('$')?;
    if !(inner.starts_with('[') && inner.ends_with(']')) {
        return None;
    }
    let chars = &inner[1..inner.len() - 1];
    if let Some((lo, hi)) = chars.split_once('-') {
        if let (Some(lo_ch), Some(hi_ch)) = (lo.chars().next(), hi.chars().next()) {
            if lo_ch as u32 <= hi_ch as u32 {
                return Some(
                    (lo_ch as u8..=hi_ch as u8)
                        .map(|b| gbnf_json_string_literal(&(b as char).to_string()))
                        .collect(),
                );
            }
        }
    }
    let mut variants: Vec<String> = chars
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| gbnf_json_string_literal(&c.to_string()))
        .collect();
    if variants.is_empty() {
        None
    } else {
        variants.dedup();
        Some(variants)
    }
}

/// Единый транслятор подсхемы → GBNF-правило значения (SSOT Schema→GBNF,
/// ТЗ спеца Задача 1). Принимает имя правила `rule_name` (без `_` — см.
/// docs/gbnf.md), подсхему поля и накопленные доп. правила. Возвращает
/// (ссылка-на-правило/литерал, нужны ли строковые правила плагина).
/// Покрывает: enum (строки/скаляры), const, Union (`string|false` с
/// потолком схемы — бывший безлимитный `verdict-json`), pattern
/// одиночного символьного класса, type boolean/number/integer/string
/// с minLength/maxLength (через канонический `string-char` плагина).
fn build_schema_value_rule(
    rule_name: &str,
    pschema: &Value,
    extra_rules: &mut Vec<String>,
) -> (String, bool) {
    // enum — литералы по SSOT-схеме (top-level и поля объекта одинаково).
    if let Some(vals) = pschema.get("enum").and_then(Value::as_array) {
        if !vals.is_empty() {
            let alts: Vec<String> = vals
                .iter()
                .map(|v| match v {
                    Value::String(s) => gbnf_json_string_literal(s),
                    Value::Bool(b) => if *b { "\"true\"".to_string() } else { "\"false\"".to_string() },
                    Value::Number(n) => format!("\"{}\"", n),
                    _ => "\"null\"".to_string(),
                })
                .collect();
            extra_rules.push(format!("{} ::= {}", rule_name, alts.join(" | ")));
            return (rule_name.to_string(), false);
        }
    }
    // const — один литерал.
    if let Some(c) = pschema.get("const") {
        let lit = match c {
            Value::String(s) => gbnf_json_string_literal(s),
            Value::Bool(true) => "\"true\"".to_string(),
            Value::Bool(false) => "\"false\"".to_string(),
            Value::Number(n) => format!("\"{}\"", n),
            Value::Null => "\"null\"".to_string(),
            _ => return ("json-string".to_string(), true),
        };
        extra_rules.push(format!("{} ::= {}", rule_name, lit));
        return (rule_name.to_string(), false);
    }
    // Union string|false с потолком схемы (e_field_kind) — ограниченной
    // заменой безлимитного verdict-json.
    if let Some(EFieldKind::Union { max_chars }) = e_field_kind(pschema) {
        extra_rules.push(format!(
            "{} ::= \"\\\"\" string-char{{1,{}}} \"\\\"\" | \"false\"",
            rule_name, max_chars
        ));
        return (rule_name.to_string(), true);
    }
    // pattern одиночного символьного класса ^[...]$ (top-level и поля).
    if let Some(pat) = pschema.get("pattern").and_then(Value::as_str) {
        if let Some(alts) = single_char_class_alternatives(pat) {
            extra_rules.push(format!("{} ::= {}", rule_name, alts.join(" | ")));
            return (rule_name.to_string(), false);
        }
    }
    match pschema.get("type").and_then(Value::as_str) {
        Some("boolean") => ("bool".to_string(), false),
        Some("number") | Some("integer") => ("json-number".to_string(), false),
        // Массив (28.12.2026, psychotherapist_v2: claims/hypotheses_updates/
        // results — массивы объектов). До этого падал в `_` и модель локально
        // вынуждена была выдать СТРОКУ вместо массива. Повторение элемента —
        // ТОЛЬКО через [`crate::infra::bounded_repeat`] (звенья ≤2000):
        // голое `{m,n}` с n>2000 движок молча развязывает (инцидент 19.12).
        // Без скобочных групп: разделитель — именованное правило `{rule}-next`.
        Some("array") => {
            const MAX_REP: u64 = crate::infra::GRAMMAR_MAX_REPETITION as u64;
            let item_rule = format!("{rule_name}-item");
            let (item_ref, item_needs) = match pschema.get("items") {
                Some(items) => build_schema_value_rule(&item_rule, items, extra_rules),
                None => ("json-string".to_string(), true),
            };
            let max = pschema
                .get("maxItems")
                .and_then(Value::as_u64)
                .unwrap_or(MAX_REP)
                .min(MAX_REP) as usize;
            let min = pschema
                .get("minItems")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(max as u64) as usize;
            let needs = item_needs || item_ref == "json-string";
            if max == 0 {
                extra_rules.push(format!("{} ::= \"[\" sp \"]\"", rule_name));
                return (rule_name.to_string(), needs);
            }
            let items_rule = format!("{rule_name}-items");
            let items_body = if min <= 1 && max == 1 {
                item_ref.clone()
            } else {
                let next_rule = format!("{rule_name}-next");
                extra_rules.push(format!("{} ::= \",\" sp {}", next_rule, item_ref));
                let rep = crate::infra::bounded_repeat(
                    &next_rule,
                    min.saturating_sub(1),
                    max.saturating_sub(1),
                );
                format!("{} {}", item_ref, rep)
            };
            extra_rules.push(format!("{} ::= {}", items_rule, items_body));
            if min >= 1 {
                extra_rules
                    .push(format!("{} ::= \"[\" sp {} sp \"]\"", rule_name, items_rule));
            } else {
                extra_rules.push(format!(
                    "{} ::= \"[\" sp \"]\" | \"[\" sp {} sp \"]\"",
                    rule_name, items_rule
                ));
            }
            (rule_name.to_string(), needs)
        }
        // Вложенный object (28.12.2026): раньше падал в `_` → строка. Порядок
        // ключей — required-порядок схемы, как в `build_value_grammar`
        // (props без preserve_order сортировался бы по алфавиту и ломал
        // причинный порядок полей).
        Some("object") => {
            let Some(props) = pschema.get("properties").and_then(Value::as_object) else {
                return ("json-string".to_string(), true);
            };
            if props.is_empty() {
                extra_rules.push(format!("{} ::= \"{{\" sp \"}}\"", rule_name));
                return (rule_name.to_string(), false);
            }
            let required: Vec<String> = pschema
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let mut ordered_keys: Vec<String> = Vec::new();
            for k in &required {
                if props.contains_key(k) && !ordered_keys.iter().any(|x| x == k) {
                    ordered_keys.push(k.clone());
                }
            }
            for k in props.keys() {
                if !ordered_keys.iter().any(|x| x == k) {
                    ordered_keys.push(k.clone());
                }
            }
            let mut fields: Vec<String> = Vec::with_capacity(ordered_keys.len());
            let mut needs_any = false;
            for (idx, k) in ordered_keys.iter().enumerate() {
                let (value_ref, needs) = build_schema_value_rule(
                    &format!("{rule_name}-prop-{idx}"),
                    &props[k],
                    extra_rules,
                );
                needs_any |= needs;
                fields.push(format!("\"\\\"{}\\\"\" sp \":\" sp {}", k, value_ref));
            }
            extra_rules.push(format!(
                "{} ::= \"{{\" sp {} sp \"}}\"",
                rule_name,
                fields.join(" \",\" sp ")
            ));
            (rule_name.to_string(), needs_any)
        }
        Some("string") => {
            let min = pschema.get("minLength").and_then(Value::as_u64);
            let max = pschema.get("maxLength").and_then(Value::as_u64);
            match max {
                Some(0) => {
                    extra_rules.push(format!("{} ::= \"\\\"\\\"\"", rule_name));
                    (rule_name.to_string(), true)
                }
                Some(m) if (1..=2048).contains(&m) => {
                    let min_or_0 = min.unwrap_or(0).min(m);
                    extra_rules.push(format!(
                        "{} ::= \"\\\"\" string-char{{{}, {}}} \"\\\"\"",
                        rule_name, min_or_0, m
                    ));
                    (rule_name.to_string(), true)
                }
                _ => {
                    if let Some(mn) = min.filter(|v| *v >= 1) {
                        if mn == 1 {
                            extra_rules.push(format!(
                                "{} ::= \"\\\"\" string-char+ \"\\\"\"",
                                rule_name
                            ));
                        } else {
                            extra_rules.push(format!(
                                "{} ::= \"\\\"\" string-char{{{},}} \"\\\"\"",
                                rule_name, mn
                            ));
                        }
                        (rule_name.to_string(), true)
                    } else {
                        ("json-string".to_string(), true)
                    }
                }
            }
        }
        _ => ("json-string".to_string(), true),
    }
}

/// Генерирует GBNF-грамматику для value-поля в зависимости от типа контракта.
fn build_value_grammar(schema: &serde_json::Value) -> String {
    // Object со свойствами — генерируем фиксированные ключи строго в
    // порядке `required` схемы (SSOT-порядок; props.keys() без preserve_order
    // сортировался бы по алфавиту и ломал причинный порядок полей).
    if schema.get("type").and_then(|t| t.as_str()) == Some("object") {
        if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
            // Порядок: required (непустой массив, ключи есть в props,
            // дедуп), иначе fallback на props.keys().
            let mut ordered_keys: Vec<String> = Vec::new();
            if let Some(req) = schema.get("required").and_then(Value::as_array) {
                if !req.is_empty() {
                    for item in req {
                        if let Some(k) = item.as_str() {
                            if props.contains_key(k) && !ordered_keys.iter().any(|x| x == k) {
                                ordered_keys.push(k.to_string());
                            }
                        }
                    }
                }
            }
            if ordered_keys.is_empty() {
                let required_set: std::collections::HashSet<String> = schema
                    .get("required")
                    .and_then(|r| r.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                ordered_keys = props
                    .keys()
                    .filter(|k| required_set.contains(*k))
                    .cloned()
                    .collect();
                if ordered_keys.is_empty() {
                    ordered_keys = props.keys().cloned().collect();
                }
            }

            let mut extra_rules: Vec<String> = Vec::new();
            let mut required_fields: Vec<String> = Vec::with_capacity(ordered_keys.len());
            for (idx, k) in ordered_keys.iter().enumerate() {
                let (value_ref, _needs) =
                    build_schema_value_rule(&format!("field-{}-value", idx), &props[k], &mut extra_rules);
                required_fields.push(format!("\"\\\"{}\\\"\" sp \":\" sp {}", k, value_ref));
            }

            let mut out = format!(
                "value-field ::= \"{{\" sp {} sp \"}}\"",
                required_fields.join(" \",\" sp ")
            );
            if !extra_rules.is_empty() {
                out.push('\n');
                out.push_str(&extra_rules.join("\n"));
            }
            return out;
        }
    }

    // Top-level неслотовые схемы: enum/const/pattern/Union/string с
    // границами/boolean/number — через единый транслятор. Скаляры-ссылки
    // (bool/json-number) подмешиваются как есть; именованное правило
    // (`value-field`) собираем из extra_rules.
    let mut extra_rules: Vec<String> = Vec::new();
    let (value_ref, _needs) = build_schema_value_rule("value-field", schema, &mut extra_rules);
    if !extra_rules.is_empty() {
        return extra_rules.join("\n");
    }
    if value_ref != "json-string" {
        return format!("value-field ::= {}", value_ref);
    }
    // Fallback — любое JSON-значение
    "value-field ::= json-string | json-number | json-bool | \"null\"".to_string()
}

/// Нормализация вердикт-union полей сигнала (06.11.2026, инцидент
/// маршрутизации: `surface_proven=true` на неподтверждённых данных).
///
/// Модель может склеить отказ с пояснением в строку `"false (пояснение)"`
/// вместо литерала `false`: контракт `anyOf [string, false]` строку
/// разрешает, а `is_proven`-потребители (compute_pattern, тул сохранения
/// кейса, пробы) считают любую непустую строку доказанным элементом —
/// пайплайн уходил на лечение недоказанных данных. Отказ устраняется
/// конструктивно (§00.2): неоднозначная форма канонизируется на ГРАНИЦЕ
/// сохранения сигнала — e-поле контракта, чья строка является склеенной
/// формой отказа, заменяется на `false` до валидации и записи в messages[].
/// Единая точка вызова — `handle_emit_signal` (слоты, конверт, облако);
/// вторая линия — `is_proven` в тулах команды (облако/исторические сигналы
/// минуют движок).
///
/// Возвращает нормализованную копию; не-объекты и схемы без union-полей
/// проходят без изменений.
pub fn normalize_signal_value(value_schema: &Value, value: &Value) -> Value {
    if value_schema.get("type").and_then(Value::as_str) == Some("object") {
        if let Some(obj) = value.as_object() {
            let props = value_schema
                .get("properties")
                .and_then(Value::as_object);
            let mut out = obj.clone();
            if let Some(props) = props {
                for (pname, pschema) in props {
                    if matches!(e_field_kind(pschema), Some(EFieldKind::Union { .. })) {
                        if let Some(Value::String(s)) = out.get(pname) {
                            if false_text_form(s) {
                                out.insert(pname.clone(), Value::Bool(false));
                            }
                        }
                    }
                }
            }
            return Value::Object(out);
        }
    }
    value.clone()
}

/// Склеенная форма отказа «false (пояснение)»: после trim строка начинается
/// с литерала «false» (без учёта регистра), за которым НЕ идёт буква/цифра
/// («falsehood» — легитимный вердикт, не форма отказа). Вердикт-тексты —
/// кириллицей, латинская «false» в начале доказанной строки не встречается.
pub(crate) fn false_text_form(s: &str) -> bool {
    let trimmed = s.trim_start();
    let head = match trimmed.get(..5) {
        Some(h) => h,
        None => return false,
    };
    if !head.eq_ignore_ascii_case("false") {
        return false;
    }
    match trimmed[5..].chars().next() {
        None => true,
        Some(c) => !c.is_alphanumeric(),
    }
}

/// ЧЕСТНАЯ валидация значения сигнала против контракта (SSOT).
///
/// Гарантирует, что `value`, присланный эмиттером в `emit_signal`, содержит все
/// ОБЯЗАТЕЛЬНЫЕ поля контракта (`required` — напр. `e1..e9`, этажи у
/// `validator_report`). Если эмиттер исказил форму — возвращаем явную ошибку,
/// которую оркестратор отдаёт эмиттеру на retry. Это исключает тихий обрыв
/// маршрутизации, когда `signal_router` не находит поле и граф завершается,
/// не дойдя до `message`-узла (см. docs/SIGNAL_CONTRACTS.md).
///
/// Проверяется именно `required`, а НЕ все `properties`: properties могут
/// описывать поля, которых у эмиттера нет по архитектуре (исторический кейс:
/// floors валидатора до 09.11.2026; 13.11.2026 их заменил единый слот
/// `pattern_vector` — план спеца). Требовать от
/// эмиттера поле, которое грамматика контракта выпустить запрещает, —
/// структурно неразрешимый отказ. Отсутствие кодо-вычислимых полей
/// маршрутизируется графом как дефицит данных (check_pattern → добор).
/// Если у контракта `required` не объявлен — консервативный фолбэк: проверяем
/// все properties (форма не сужается незаметно для автора схемы).
/// Рекурсивный валидатор значения сигнала по подсхеме (SSOT Schema→value,
/// ТЗ спеца Задача 2). Проверяет на любом уровне: enum (точное
/// совпадение), const, Union string|false (только Bool(false) или строка
/// в пределах maxLength; Bool(true) НЕ валиден), type (string с
/// minLength/maxLength по `chars().count()` и pattern через regex,
/// boolean, integer, number, array+items, object с required/
/// additionalProperties:false и рекурсией в свойства). Для object —
/// прежняя дружественная пара-проверка eN/eN_text и сообщения о
/// недостающих полях сохранены дословно (совместимость тестов).
fn validate_value_against_schema(
    contract_key: &str,
    schema: &Value,
    value: &Value,
    field: Option<&str>,
) -> Result<(), String> {
    let field_label = field.unwrap_or("value");
    // enum — на любом уровне.
    if let Some(vals) = schema.get("enum").and_then(Value::as_array) {
        if !vals.is_empty() && !vals.iter().any(|v| v == value) {
            let allowed: Vec<String> = vals.iter().map(|v| v.to_string()).collect();
            return Err(format!(
                "Ошибка: поле '{}' контракта '{}' должно быть одним из [{}], получено {}. Исправь и вызови СНОВА.",
                field_label,
                contract_key,
                allowed.join(", "),
                value
            ));
        }
        // Enum задан — дальше проверять нечего (значение уже сверено).
        if !vals.is_empty() {
            return Ok(());
        }
    }
    // const — равенство.
    if let Some(c) = schema.get("const") {
        if c != value {
            return Err(format!(
                "Ошибка: поле '{}' контракта '{}' должно быть константой {}, получено {}. Исправь и вызови СНОВА.",
                field_label, contract_key, c, value
            ));
        }
        return Ok(());
    }
    // Union string|false через e_field_kind.
    if let Some(EFieldKind::Union { max_chars }) = e_field_kind(schema) {
        let ok = match value {
            Value::Bool(false) => true,
            Value::String(s) => {
                !s.trim().is_empty() && s.chars().count() <= max_chars
            }
            _ => false,
        };
        if !ok {
            return Err(format!(
                "Ошибка: поле '{}' контракта '{}' должно быть непустой строкой (не длиннее {} символов) или false. Исправь и вызови СНОВА.",
                field_label, contract_key, max_chars
            ));
        }
        return Ok(());
    }
    // Произвольный anyOf: валидно, если проходит ≥1 подсхема.
    if let Some(variants) = schema.get("anyOf").and_then(Value::as_array) {
        let mut last_err: Option<String> = None;
        for sub in variants {
            match validate_value_against_schema(contract_key, sub, value, field) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = Some(e),
            }
        }
        return Err(last_err.unwrap_or_else(|| {
            format!(
                "Ошибка: поле '{}' контракта '{}' не проходит ни одну ветку anyOf. Исправь и вызови СНОВА.",
                field_label, contract_key
            )
        }));
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => {
            let s = match value.as_str() {
                Some(s) => s,
                None => {
                    return Err(format!(
                        "Ошибка: поле '{}' контракта '{}' должно быть строкой, получено {}. Исправь и вызови СНОВА.",
                        field_label, contract_key, value
                    ))
                }
            };
            let len = s.chars().count();
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
                if (len as u64) < min {
                    return Err(format!(
                        "Ошибка: поле '{}' контракта '{}' слишком короткое: {} символов (минимум {}). Исправь и вызови СНОВА.",
                        field_label, contract_key, len, min
                    ));
                }
                if min >= 1 && s.trim().is_empty() {
                    return Err(format!(
                        "Ошибка: поле '{}' контракта '{}' не может быть пустым или состоящим только из пробелов. Исправь и вызови СНОВА.",
                        field_label, contract_key
                    ));
                }
            }
            if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
                if (len as u64) > max {
                    return Err(format!(
                        "Ошибка: поле '{}' контракта '{}' слишком длинное: {} символов (лимит {}). Исправь и вызови СНОВА.",
                        field_label, contract_key, len, max
                    ));
                }
            }
            if let Some(pat) = schema.get("pattern").and_then(Value::as_str) {
                if let Ok(re) = regex::Regex::new(pat) {
                    if !re.is_match(s) {
                        return Err(format!(
                            "Ошибка: поле '{}' контракта '{}' должно соответствовать шаблону {}, получено «{}». Исправь и вызови СНОВА.",
                            field_label, contract_key, pat, s
                        ));
                    }
                }
            }
            Ok(())
        }
        Some("boolean") => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(format!(
                    "Ошибка: поле '{}' контракта '{}' должно быть true/false, получено {}. Исправь и вызови СНОВА.",
                    field_label, contract_key, value
                ))
            }
        }
        Some("integer") => {
            if value.as_i64().is_some() || value.as_u64().is_some() {
                Ok(())
            } else {
                Err(format!(
                    "Ошибка: поле '{}' контракта '{}' должно быть целым числом, получено {}. Исправь и вызови СНОВА.",
                    field_label, contract_key, value
                ))
            }
        }
        Some("number") => {
            if value.is_number() {
                Ok(())
            } else {
                Err(format!(
                    "Ошибка: поле '{}' контракта '{}' должно быть числом, получено {}. Исправь и вызови СНОВА.",
                    field_label, contract_key, value
                ))
            }
        }
        Some("array") => {
            let arr = match value.as_array() {
                Some(a) => a,
                None => {
                    return Err(format!(
                        "Ошибка: поле '{}' контракта '{}' должно быть массивом, получено {}. Исправь и вызови СНОВА.",
                        field_label, contract_key, value
                    ))
                }
            };
            if let Some(items) = schema.get("items") {
                for (i, item) in arr.iter().enumerate() {
                    let item_field = format!("{}[{}]", field_label, i);
                    validate_value_against_schema(contract_key, items, item, Some(&item_field))?;
                }
            }
            Ok(())
        }
        Some("object") => {
            let obj = match value.as_object() {
                Some(o) => o,
                None => {
                    return Err(format!(
                        "Ошибка: поле '{}' контракта '{}' должно быть объектом, получено {}. Исправь и вызови СНОВА.",
                        field_label, contract_key, value
                    ))
                }
            };
            let props = schema.get("properties").and_then(Value::as_object);
            let required_fields: Vec<String> =
                if let Some(required) = schema.get("required").and_then(Value::as_array) {
                    required
                        .iter()
                        .filter_map(|r| r.as_str().map(|s| s.to_string()))
                        .collect()
                } else if let Some(props) = props {
                    props.keys().cloned().collect()
                } else {
                    Vec::new()
                };
            // Пары боевого валидатора (13.11.2026): bool-канал + текст.
            let pair_keys: std::collections::HashMap<String, String> = slot_verdict_plan(schema)
                .map(|plan| {
                    plan.e_slots
                        .iter()
                        .filter_map(|spec| match spec {
                            SlotSpec::Pair { bool_key, text_key, .. } => {
                                Some((bool_key.clone(), text_key.clone()))
                            }
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut missing: Vec<String> = Vec::new();
            for pname in &required_fields {
                if !obj.contains_key(pname.as_str()) {
                    missing.push(pname.clone());
                    continue;
                }
                if let Some(ps) = props.and_then(|p| p.get(pname.as_str())) {
                    if matches!(e_field_kind(ps), Some(EFieldKind::Union { .. })) {
                        let shape_ok = match obj.get(pname.as_str()) {
                            Some(Value::Bool(false)) => true,
                            Some(Value::String(s)) => !s.trim().is_empty(),
                            _ => false,
                        };
                        if !shape_ok {
                            let max_chars = match e_field_kind(ps) {
                                Some(EFieldKind::Union { max_chars }) => max_chars,
                                _ => 0,
                            };
                            return Err(format!(
                                "Ошибка: поле '{}' контракта '{}' должно быть вердикт-текстом (непустая строка, не длиннее {} символов) или false. Исправь и вызови СНОВА.",
                                pname, contract_key, max_chars
                            ));
                        }
                    }
                }
                if let Some(text_key) = pair_keys.get(pname.as_str()) {
                    let shape_ok = matches!(
                        (obj.get(pname.as_str()), obj.get(text_key.as_str())),
                        (Some(Value::Bool(_)), Some(Value::String(_)))
                    );
                    if !shape_ok {
                        return Err(format!(
                            "Ошибка: поле '{}' контракта '{}' должно быть true/false, а '{}' — строкой (пустой при false). Исправь и вызови СНОВА.",
                            pname, contract_key, text_key
                        ));
                    }
                }
            }
            if !missing.is_empty() {
                return Err(format!(
                    "Ошибка: emit_signal для '{}' требует все поля контракта [{}], но в value их нет. Исправь и вызови СНОВА.",
                    contract_key, missing.join(", ")
                ));
            }
            // additionalProperties:false — лишние ключи запрещены.
            if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
                if let Some(props) = props {
                    let extra: Vec<String> = obj
                        .keys()
                        .filter(|k| !props.contains_key(k.as_str()))
                        .cloned()
                        .collect();
                    if !extra.is_empty() {
                        return Err(format!(
                            "Ошибка: поле '{}' контракта '{}' содержит лишние ключи [{}], которых нет в контракте. Исправь и вызови СНОВА.",
                            field_label,
                            contract_key,
                            extra.join(", ")
                        ));
                    }
                }
            }
            // Рекурсия в каждое присутствующее свойство из properties.
            if let Some(props) = props {
                for (k, v) in obj.iter() {
                    if let Some(ps) = props.get(k.as_str()) {
                        validate_value_against_schema(contract_key, ps, v, Some(k.as_str()))?;
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn validate_signal_value(contract: &SignalContract, value: &Value) -> Result<(), String> {
    validate_value_against_schema(&contract.key, &contract.value_schema, value, None)
}


/// Детерминированное извлечение значения сигнала из ТЕКСТА ответа агента по
/// контракту. НЕ делает LLM-вызов. Используется как fallback, когда агент не
/// вызвал `emit_signal` нативно.
///
/// Поддерживаемые виды `value_schema`:
/// - `enum` (массив строк) → первая совпавшая подстрока (топ-уровневые
///   контракты продакшеном не используются, семантика сохранена);
/// - `object` → свойства ТОЛЬКО по привязке к ключу — пара `"имя": значение`
///   в тексте ответа: enum-свойства сверяются со списком значений, строковые/
///   bool/anyOf — через [`find_verdict_from`]. Если в schema объявлен непустой
///   `required`, сигнал собирается ТОЛЬКО из полного набора полей, иначе
///   `None` — частичный сигнал это изготовление отсутствующей информации
///   (fallback-путь `validate_signal_value` не проходит: он зовётся только
///   на нативном пути `dispatch.rs`);
/// - `pattern` вида `^[1-9]$` → первый символ из набора.
/// Возвращает `None`, если честная пара не нашлась (тогда сигнал не
/// сохраняется — срабатывает ветка «Fallback не смог» в orchestrator).
pub fn extract_signal_value_from_text(contract: &SignalContract, text: &str) -> Option<Value> {
    let schema = &contract.value_schema;

    // 1) enum (массив строк)
    if let Some(enum_vals) = schema.get("enum").and_then(|e| e.as_array()) {
        for v in enum_vals {
            if let Some(s) = v.as_str() {
                if !s.is_empty() && text.contains(s) {
                    return Some(Value::String(s.to_string()));
                }
            }
        }
        return None;
    }

    // 2) object: свойства извлекаются ТОЛЬКО по привязке к ключу — пара
    //    `"имя": значение` в тексте. Голый contains по значениям запрещён:
    //    он изготовлял сигнал из шума текста (кейс 1794163621028 — «1» из
    //    «**Element 1:**» сматчилась в floor0_type/floor1_type, а все
    //    required-поля без enum терялись молча).
    if schema.get("type").and_then(|t| t.as_str()) == Some("object") {
        let required: Vec<&str> = schema
            .get("required")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
            let mut obj = serde_json::Map::new();
            for (pname, pschema) in props {
                if let Some(enum_vals) = pschema.get("enum").and_then(|e| e.as_array()) {
                    if let Some(v) = extract_anchored_enum_value(pname, enum_vals, text) {
                        obj.insert(pname.clone(), v);
                    }
                } else {
                    // Не-enum свойство: строка / bool / anyOf — SSOT-парсер
                    // вердиктов (как в слотовой сборке). Числовые и прочие
                    // формы он не распознаёт — поле просто не попадёт в объект.
                    let allow_text = pschema.get("type").and_then(Value::as_str) == Some("string")
                        || pschema
                            .get("anyOf")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter().any(|s| {
                                    s.get("type").and_then(Value::as_str) == Some("string")
                                })
                            })
                            .unwrap_or(false);
                    if let Some((verdict, _)) = find_verdict_from(text, 0, pname, allow_text) {
                        obj.insert(pname.clone(), verdict.into_value());
                    }
                }
            }
            // Гейт целостности: неполный required-набор — не сигнал
            // (§00.2: отсутствующая информация не изготавливается).
            if required.is_empty() {
                if !obj.is_empty() {
                    return Some(Value::Object(obj));
                }
            } else if required.iter().all(|r| obj.contains_key(*r)) {
                return Some(Value::Object(obj));
            }
        }
        return None;
    }

    // 3) pattern одиночного символа (напр. ^[1-9]$)
    if let Some(pat) = schema.get("pattern").and_then(|p| p.as_str()) {
        if let Some(inner) = pat.strip_prefix('^').and_then(|p| p.strip_suffix('$')) {
            if inner.starts_with('[') && inner.ends_with(']') {
                let set: Vec<char> = inner[1..inner.len() - 1].chars().collect();
                // Диапазон вида X-Y (напр. "1-9")
                if set.len() == 3 && set[1] == '-' {
                    let (lo, hi) = (set[0], set[2]);
                    for ch in text.chars() {
                        if ch >= lo && ch <= hi {
                            return Some(Value::String(ch.to_string()));
                        }
                    }
                } else {
                    for ch in text.chars() {
                        if set.contains(&ch) {
                            return Some(Value::String(ch.to_string()));
                        }
                    }
                }
            }
        }
    }

    None
}

/// Ключ-привязанное извлечение enum-свойства объекта: ищет в тексте пару
/// `"имя": "значение"` (строка с экранированием через [`scan_json_string`]) и
/// возвращает значение, только если оно входит в enum-список свойства.
/// Перебор вхождений: не-enum значение после ключа не сматчивается, поиск
/// продолжается дальше по тексту.
fn extract_anchored_enum_value(pname: &str, enum_vals: &[Value], text: &str) -> Option<Value> {
    let needle = format!("\"{}\"", pname);
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find(&needle) {
        let abs = search_from + rel;
        let after = text[abs + needle.len()..].trim_start();
        if let Some(rest) = after.strip_prefix(':') {
            let v = rest.trim_start();
            if let Some(inner) = v.strip_prefix('"') {
                if let Some(s) = scan_json_string(inner) {
                    if enum_vals.iter().any(|e| e.as_str() == Some(s.as_str())) {
                        return Some(Value::String(s));
                    }
                }
            }
        }
        search_from = abs + needle.len();
    }
    None
}

/// Вариант B: собирает значение слотового контракта из **слотовых вердиктов** —
/// пар `"e<N>": <вердикт>`, которые идут сразу за меткой каждого слота
/// (`Element <N>: `), плюс строковых вердиктов финальных слотов
/// (`"target": "…"`) — см. [`slot_verdict_plan`].
///
/// SSOT: слоты — единственный источник вердикта; конверта для таких
/// контрактов не существует (грамматика его не выпускает). Сборка
/// ПРОГРЕССИРУЮЩИМ курсором (05.11.2026): метка слота ищется только ПОСЛЕ
/// вердикта предыдущего, поэтому цитата формата в вердикт-тексте
/// (раньше — риск перехвата у глобального скана) не может стать якорем или
/// вердиктом.
/// Общий think-блок стоит ПЕРЕД первым слотом и может упоминать метку
/// `Element 1: ` у себя внутри — такая метка не становится источником
/// вердикта: дума исключается якорем `</think>` (тело думы запрещает
/// `</think`, [`crate::infra::THINK_BODY_RULE`]), первое закрытие после
/// метки — конец думы, вердикт ищется за ним. Тем же правилом собирается и
/// ответ прежнего формата (дума внутри каждого слота). У облачных ответов
/// think-тегов нет — вердикт ищется прямо от метки.
/// Если хоть один слот не собран — `None`: сигнал не собран, и штатные
/// ретраи формата работают как раньше.
/// Результат слотовой сборки с диагностикой провала (P0, 09.11.2026): провал
/// был тихим (`None` без причин) — guard ретраил вслепую, а какие слоты модели
/// не написали, нигде не сохранялось. Теперь каждый пропуск виден в логе.
#[derive(Debug, Default)]
pub struct SlotAssemblyDiag {
    /// Собранное значение: `Some` ⇔ `missing` пуст (провал атомарен, как и было).
    pub value: Option<Value>,
    /// Причины провала: «e1: нет якоря "Element 1: "», «e2: якорь есть, вердикт не распознан».
    pub missing: Vec<String>,
}

/// Якорь вердикта слота: конец думы (метка найдена внутри think-блока) либо
/// сама метка (слоты за общим think-блоком; облачный ответ — тегов think нет).
/// Тело думы запрещает `</think` ([`crate::infra::THINK_BODY_RULE`]), поэтому
/// первое закрытие после метки — конец думы.
fn slot_verdict_anchor(text: &str, after_label: usize) -> usize {
    match text[after_label..].find("</think>") {
        Some(r) => after_label + r + "</think>".len(),
        None => after_label,
    }
}

/// То же, что [`assemble_slot_signal_value`], но вместо тихого `None` возвращает
/// список причин провала по каждому слоту. Обход зеркалит сборку; на пропуске
/// не останавливается, а собирает ВСЕ причины (диагностика), при этом `value`
/// остаётся `None`, если хоть один слот не собран (семантика атомарности — SSOT).
pub fn assemble_slot_signal_value_diag(schema: &Value, text: &str) -> SlotAssemblyDiag {
    let mut diag = SlotAssemblyDiag::default();
    let Some(plan) = slot_verdict_plan(schema) else {
        return diag; // не слотовый контракт — сборки нет и причин нет
    };
    let mut obj = serde_json::Map::new();
    let mut cursor = 0usize;
    for spec in &plan.e_slots {
        let label = spec.label();
        match text[cursor..].find(label) {
            Some(rel) => {
                let after_label = cursor + rel + label.len();
                let anchor = slot_verdict_anchor(text, after_label);
                match spec {
                    SlotSpec::Bool { key, .. } => {
                        match find_verdict_from(text, anchor, key, false) {
                            Some((verdict, past_key)) => {
                                obj.insert(key.clone(), verdict.into_value());
                                cursor = past_key;
                            }
                            None => diag.missing.push(format!(
                                "{key}: якорь есть, вердикт \"{key}\": … после него не распознан"
                            )),
                        }
                    }
                    SlotSpec::Union { key, .. } => {
                        match find_verdict_from(text, anchor, key, true) {
                            Some((verdict, past_key)) => {
                                obj.insert(key.clone(), verdict.into_value());
                                cursor = past_key;
                            }
                            None => diag.missing.push(format!(
                                "{key}: якорь есть, вердикт \"{key}\": … после него не распознан"
                            )),
                        }
                    }
                    SlotSpec::Pair { bool_key, text_key, .. } => {
                        // Пара атомарна: bool-вердикт, СРАЗУ за ним текст;
                        // курсор проходит ОБА канала до следующего слота (цитаты
                        // формата в думах дальше по тексту не находятся повторно).
                        // При отказе любого канала пара целиком не вставляется —
                        // объект не соберётся (missing непуст).
                        match find_verdict_from(text, anchor, bool_key, false) {
                            Some((Verdict::Bool(b), past_bool)) => {
                                match find_verdict_from(text, past_bool, text_key, true) {
                                    Some((Verdict::Text(tv), past_text)) => {
                                        obj.insert(bool_key.clone(), Value::Bool(b));
                                        obj.insert(text_key.clone(), Value::String(tv));
                                        cursor = past_text;
                                    }
                                    _ => diag.missing.push(format!(
                                        "{text_key}: якорь есть, вердикт \"{text_key}\": \"…\" сразу после \"{bool_key}\" не распознан"
                                    )),
                                }
                            }
                            _ => diag.missing.push(format!(
                                "{bool_key}: якорь есть, вердикт \"{bool_key}\": true|false после него не распознан"
                            )),
                        }
                    }
                }
            }
            None => {
                let key = match spec {
                    SlotSpec::Bool { key, .. } | SlotSpec::Union { key, .. } => key.as_str(),
                    SlotSpec::Pair { bool_key, .. } => bool_key.as_str(),
                };
                diag.missing
                    .push(format!("{key}: нет якоря «{label}»"));
            }
        }
    }
    for (label, key) in &plan.trailing {
        match text[cursor..].find(label.as_str()) {
            Some(rel) => {
                let after_label = cursor + rel + label.len();
                // Собственного дум-тела у финальных слотов нет (19.12.2026 —
                // общий think-блок впереди), якорь тот же: метка внутри общей
                // думы → конец думы, иначе сама метка. Ответ прежнего формата
                // (дума в слоте) и облачный ответ без тегов собираются тем же
                // правилом.
                let anchor = slot_verdict_anchor(text, after_label);
                match find_verdict_from(text, anchor, key, true) {
                    Some((verdict, past_key)) => {
                        obj.insert(key.clone(), verdict.into_value());
                        cursor = past_key;
                    }
                    None => diag
                        .missing
                        .push(format!("{key}: якорь есть, вердикт \"{key}\": … после него не распознан")),
                }
            }
            None => diag
                .missing
                .push(format!("{key}: нет якоря «{label}»")),
        }
    }
    diag.value = if diag.missing.is_empty() {
        Some(Value::Object(obj))
    } else {
        None
    };
    diag
}

pub fn assemble_slot_signal_value(schema: &Value, text: &str) -> Option<Value> {
    assemble_slot_signal_value_diag(schema, text).value
}

/// Форма вердикта e-поля: булев литерал или вердикт-текст (union
/// `string|false` из схемы; у булевых слотов текст не допускается).
enum Verdict {
    Bool(bool),
    Text(String),
}

impl Verdict {
    fn into_value(self) -> Value {
        match self {
            Verdict::Bool(b) => Value::Bool(b),
            Verdict::Text(s) => Value::String(s),
        }
    }
}

/// Первое `"ключ": <вердикт>` в тексте с позиции `from` (байтовое смещение).
/// Возвращает значение и позицию ЗА литералом ключа — прогрессирующий курсор
/// сборки продолжает поиск следующего слота отсюда, чтобы цитаты формата в
/// дум-теле не находились повторно. Вхождения без вердикта после двоеточия
/// пропускаются (модельный текст мог упомянуть ключ в мысли);
/// продолжение идентификатора после `true`/`false` отбраковывается
/// (защита от `trueish`). `allow_text = false` — булев слот: строки
/// пропускаются (прежняя семантика `find_bool_after_key`).
fn find_verdict_from(
    text: &str,
    from: usize,
    key: &str,
    allow_text: bool,
) -> Option<(Verdict, usize)> {
    let needle = format!("\"{}\"", key);
    let mut search_from = from;
    while let Some(rel) = text[search_from..].find(&needle) {
        let abs = search_from + rel;
        let after = text[abs + needle.len()..].trim_start();
        if let Some(rest) = after.strip_prefix(':') {
            let v = rest.trim_start();
            if let Some(inner) = v.strip_prefix('"') {
                if allow_text {
                    if let Some(s) = scan_json_string(inner) {
                        return Some((Verdict::Text(s), abs + needle.len()));
                    }
                }
            } else {
                for (lit, val) in [("true", true), ("false", false)] {
                    if let Some(tail) = v.strip_prefix(lit) {
                        let ident_continues = tail
                            .chars()
                            .next()
                            .map(|c| c.is_alphanumeric() || c == '_')
                            .unwrap_or(false);
                        if !ident_continues {
                            return Some((Verdict::Bool(val), abs + needle.len()));
                        }
                    }
                }
            }
        }
        search_from = abs + needle.len();
    }
    None
}

/// Первое `"ключ": true|false` в тексте (легаси-обёртка: юнит-проверки
/// отбраковки идентификаторов и булевых слотов).
#[cfg(test)]
fn find_bool_after_key(text: &str, key: &str) -> Option<bool> {
    match find_verdict_from(text, 0, key, false) {
        Some((Verdict::Bool(b), _)) => Some(b),
        _ => None,
    }
}

/// Скан JSON-строки от содержимого ПОСЛЕ открывающей кавычки; возвращает
/// декодированное содержимое до закрывающей кавычки. Экраны декодируются
/// (`\n \t \r \b \f \/ \" \\` и `\uXXXX`): вердикт с «<», выпущенный
/// грамматикой как `\u003c`, обязан дойти до потребителя литералом «<» —
/// иначе serde при сериализации переэкранирует экран повторно и карточка
/// покажет `\u003c`. Незакрытая строка или битый `\u` — `None` (честный
/// отказ сборке, штатный ретрай формата); неизвестный экран сохраняется
/// как есть.
fn scan_json_string(inner: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('b') => out.push('\u{0008}'),
                Some('f') => out.push('\u{000C}'),
                Some('/') => out.push('/'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('u') => {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(code)?);
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return None,
            },
            '"' => return Some(out),
            _ => out.push(c),
        }
    }
    None
}
/// Полностью инлайн-схемы агентов (карта agent_id → контракт) для отладки/тестов.
#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn load_all_signal_contracts(signals_dir: &Path) -> HashMap<String, SignalContract> {
    let mut map = HashMap::new();
    let path = signals_dir.join("root.schema.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return map };
    let Ok(root) = serde_json::from_str::<Value>(&text) else { return map };
    let Some(agents) = root.get("agents").and_then(|a| a.as_object()) else { return map };
    for (agent_id, agent) in agents {
        let Some(key) = agent.get("key").and_then(Value::as_str) else { continue };
        let Some(value_schema) = agent.get("value") else { continue };
        map.insert(
            agent_id.clone(),
            SignalContract { key: key.to_string(), value_schema: value_schema.clone() },
        );
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn schema_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents/psychotherapist/signals/root.schema.json")
    }

    #[test]
    fn root_schema_parses_and_has_all_emitters() {
        let text = std::fs::read_to_string(schema_path()).expect("root.schema.json прочитать");
        let root: Value = serde_json::from_str(&text).expect("root.schema.json — валидный JSON");
        let agents = root.get("agents").expect("ключ agents");
        // soma_translator исключён 03.11.2026: пользовательский агент без контракта.
        // Ключи — локальные пути внутри команды (26.11.2026, Паттерн B): плоский
        // ключ не найдётся никогда, агент остался бы без грамматики сигнала.
        for id in ["backend/validator", "archive/focus_keeper"] {
            let a = agents.get(id).unwrap_or_else(|| panic!("агент {id} в контракте"));
            assert!(a.get("key").is_some(), "{id}: key");
            assert!(a.get("value").is_some(), "{id}: value");
        }
    }

    /// Ключи `agents` в `root.schema.json` обязаны быть `local_id()` живых агентов.
    ///
    /// Контракт ищется по локальному пути внутри команды
    /// (`orchestrator/mod.rs` → `load_signal_contract(&signals_dir, agent.local_id())`).
    /// Если ключ разойдётся с раскладкой файлов, контракт не найдётся НИКОГДА —
    /// и агент молча работал бы без структурного принуждения к форме ответа
    /// (ровно тот отказ, который грамматика обязана делать невозможным).
    #[test]
    fn signal_schema_keys_are_live_agent_local_ids() {
        use crate::domain::agent_manager::load_agents;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("корень проекта")
            .join("agents");
        let agents = load_agents(&root).expect("агенты прочитаны");
        let contracts = load_all_signal_contracts(&root.join("psychotherapist").join("signals"));
        assert!(!contracts.is_empty(), "схема сигналов психотерапевта не прочитана");

        for key in contracts.keys() {
            let full = format!("psychotherapist/{}", key);
            let found = agents.iter().find(|a| a.id == full).unwrap_or_else(|| {
                panic!(
                    "у ключа сигнала '{}' нет агента '{}' — контракт никогда не будет найден \
                     (load_signal_contract ищет по local_id)",
                    key, full
                )
            });
            assert_eq!(
                found.local_id(),
                key,
                "ключ '{}' не совпадает с local_id агента '{}'",
                key,
                found.id
            );
        }
    }

    #[test]
    fn load_contract_pulls_key_and_value() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        assert_eq!(c.key, "validator_report");
        // Пары (план спеца 13.11.2026): канал решения — ЛИТЕРАЛ bool
        // (`eN`), текст — отдельная строка `eN_text` (minLength 0 —
        // пустая при false; заглушки-строки в канале решения невозможны).
        // Вердикт-union остался только у слоёв-стендов/проб.
        assert_eq!(e_field_kind(&c.value_schema["properties"]["e1"]), Some(EFieldKind::Bool));
        assert_eq!(
            c.value_schema["properties"]["e1_text"]["type"],
            "string",
            "eN_text — строка-суть элемента для кейса/схемы"
        );
        // 9 пар (eN + eN_text) + target (мишень). Вектор из контракта
        // валидатора УБРАН (18.12.2026, план спеца): единственный владелец
        // вектора — core_hypothesizer (`core_hypothesis.vector_1_id`), иначе
        // два агента выбирали вектор независимо и расходились.
        assert_eq!(c.value_schema["required"].as_array().map(|e| e.len()), Some(19));
        assert!(
            c.value_schema["properties"].get("pattern_vector").is_none(),
            "pattern_vector не принадлежит валидатору: вектор выбирает core_hypothesizer"
        );
        // target — ПОСЛЕДНИЙ в required (порядок required = порядок слотов
        // грамматики; финальные строковые слоты идут после всех e-слотов).
        assert_eq!(
            c.value_schema["required"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(Value::as_str),
            Some("target"),
            "target обязан быть последним слотом контракта"
        );
        // Хвост required = порядок финальных слотов грамматики (после e9_text):
        // target — мишень разбора.
        let required_tail: Vec<&str> = c.value_schema["required"]
            .as_array()
            .expect("required массив")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            required_tail[18..],
            ["target"],
            "после e-пар остаётся только target (последний)"
        );
    }

    /// Вектор живёт в контракте core_hypothesizer (18.12.2026): `vector_1_id`
    /// — enum каталога, `next_step` — развилка immerse/deepen. Один владелец
    /// вектора на всю систему: валидатор его больше не выбирает.
    #[test]
    fn core_hypothesizer_owns_the_pattern_vector() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/core_hypothesizer")
            .expect("контракт core_hypothesizer");
        assert_eq!(c.key, "core_hypothesis");
        let props = &c.value_schema["properties"];
        assert!(
            props.get("vector_1_id").is_some(),
            "vector_1_id — единственный канал выбора сквозного вектора"
        );
        assert!(
            props.get("vector_2_id").is_none() && props.get("vector_1_e3").is_none(),
            "каталоговые поля e3/vector_2 в сигнал не входят: текст боли живёт в каталоге psycho.rs"
        );
        assert_eq!(
            props["vector_1_id"]["enum"]
                .as_array()
                .map(|e| e.len()),
            Some(9),
            "enum vector_1_id — 9 векторов каталога"
        );
        assert_eq!(
            props["vector_1_id"]["enum"][0], "Core 5 | Protection 7 | Symptom 1",
            "первый литерал — первый вектор каталога"
        );
        assert!(
            !props["vector_1_id"]["enum"]
                .as_array()
                .expect("enum массив")
                .iter()
                .any(|v| v == "none"),
            "enum vector_1_id не содержит 'none': контракт требует выбора вектора"
        );
        assert_eq!(
            props["next_step"]["enum"].as_array().map(|e| e.len()),
            Some(2),
            "next_step — развилка immerse/deepen"
        );
        assert_eq!(
            props["vector_decision"]["enum"].as_array().map(|e| e.len()),
            Some(3),
            "vector_decision — initial/keep/switch_contradiction"
        );
        assert_eq!(
            c.value_schema["required"].as_array().map(|e| e.len()),
            Some(7),
            "контракт core_hypothesizer — 7 обязательных полей"
        );
        assert!(
            props.get("question_focus").is_none(),
            "question_focus удалён: фокус вопроса задаёт режим (immerse/deepen)"
        );
    }

    /// Регрессия: soma_translator — ПОЛЬЗОВАТЕЛЬСКИЙ агент без сигнального
    /// контракта (03.11.2026): контракт GBNF-конвертом съедал пользовательскую
    /// расшифровку (ответ агента целиком становился думой+JSON-конвертом),
    /// рукость теперь определяется фактом `handedness` (facts.yaml), а не
    /// сигналом. Записи в схеме быть не должно.
    #[test]
    fn soma_translator_is_not_a_signal_emitter() {
        let text = std::fs::read_to_string(schema_path()).expect("root.schema.json прочитать");
        let root: Value = serde_json::from_str(&text).expect("root.schema.json — валидный JSON");
        let agents = root.get("agents").expect("ключ agents");
        assert!(
            agents.get("soma_translator").is_none(),
            "soma_translator не сигнал-эмиттер: расшифровка идёт в чат, рукость — факт handedness"
        );
    }

    #[test]
    fn unknown_agent_returns_none() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        assert!(load_signal_contract(dir, "no_such_agent").is_none());
    }

    /// Граница размышления обязана быть В ГРАММАТИКЕ: без неё модель выжигает
    /// весь `n_predict` в think и не возвращает конверт вообще (воспроизведено
    /// на `somatic_throat_fever`, `tasks/09.10.26 …md` §7).
    #[test]
    fn think_budget_is_written_into_grammar() {
        let contract = SignalContract {
            key: "validator_surface".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": { "e1": { "type": "boolean" }, "e2": { "type": "boolean" } },
                "required": ["e1", "e2"]
            }),
        };
        let bounded = build_signal_envelope_grammar_with_think_budget(&contract, Some(1400));
        let bounded_draft = bounded
            .lines()
            .find(|line| line.starts_with("draft ::="))
            .unwrap_or_default();
        // Минимум содержания (решение владельца 01.11.2026, Вариант A): тело
        // дум-блока = минимальный прогон + ужатый потолок, пустой блок невозможен.
        let min = slot_min_chars(Some(1400));
        assert!(
            min == 175,
            "формула MIN = max(24, B/8) фиксируется до прогона: {}",
            min
        );
        assert!(
            bounded_draft.contains(&format!(
                "think-char{{{}}} think-char{{0,{}}}",
                min,
                1400 - min
            )),
            "в грамматике нет минимума содержания и ужатого потолка: {}",
            bounded_draft
        );
        // Вариант B (19.12.2026): за общим think-блоком идут слоты вердиктов —
        // токен вердикта стоит СРАЗУ за меткой своего слота, без дум-тела.
        assert!(
            bounded.contains(r#"slot-1 ::= "Element 1: " "\"e1\": " bool"#),
            "вердикт-литерал слота 1 потерян: {}",
            bounded
        );
        // Агент без объявленного потолка: черновик не ограничен грамматикой,
        // бюджет задаёт движок (`max_gen_tokens` из конфига пользователя);
        // минимум содержания держится и здесь (пустой блок невозможен при любой
        // конфигурации), хвост остаётся неограниченным.
        let unbounded = build_signal_envelope_grammar(&contract);
        let unbounded_draft = unbounded
            .lines()
            .find(|line| line.starts_with("draft ::="))
            .unwrap_or_default();
        assert!(
            !unbounded_draft.contains("{0,"),
            "грамматика без бюджета не должна получать границу: {}",
            unbounded_draft
        );
        assert!(
            unbounded_draft.contains("think-char*"),
            "неограниченный хвост потерян"
        );
        assert!(
            unbounded_draft.contains(&format!("think-char{{{}}}", slot_min_chars(None))),
            "минимум содержания потерян в блоке без формального потолка: {}",
            unbounded_draft
        );
        // Закрывающий литерал блока обязан пережить трансформацию минимума
        // (дефект 01.11.2026: bounded-ветка теряла хвост после квантификатора —
        // think не закрывался, конверт уходил внутрь незакрытой мысли).
        // Литерал НЕ переписывается руками (чаннель-глитч): берётся срезом из
        // неограниченной строки по якорю тела `think-char*`.
        let close_tail = unbounded_draft
            .split("think-char*")
            .nth(1)
            .expect("хвост неограниченного блока после класса")
            .to_string();
        assert!(
            !close_tail.trim().is_empty() && bounded_draft.ends_with(&close_tail),
            "закрывающий литерал потерян в ограниченном блоке: {}",
            bounded_draft
        );
        // Число дум-блоков и слотов не зависит от потолка: их задаёт контракт.
        // Слотовый режим (e-контракт): ОДИН общий дум-блок, затем слоты
        // поимённо через sp-разделитель, потолок меняет только тело блока.
        assert!(
            bounded.contains("drafts-block ::= draft sp slot-1 sp slot-2")
                && unbounded.contains("drafts-block ::= draft sp slot-1 sp slot-2"),
            "потолок не должен менять число дум-блоков и слотов"
        );
        assert!(
            bounded.contains(r#"slot-1 ::= "Element 1: ""#),
            "якорь слота 1 потерян: {}",
            bounded
        );
        // Остальная форма конверта одинакова — граница меняет только черновик.
        assert_eq!(
            bounded.lines().count(),
            unbounded.lines().count(),
            "структура грамматики разъехалась"
        );
    }

    /// Перенос строки внутри ограниченного черновика РАЗРЕШЁН (решение
    /// владельца 31.10.2026): черновики по элементам модель пишет списками
    /// («Элемент 3: … → false»), запрет `\n` вынуждал её в одну длинную
    /// строку. `<` исключён по-прежнему — иначе модель ушла бы в `<think>`
    /// внутри `<think>`.
    #[test]
    fn bounded_draft_allows_newlines() {
        let contract = SignalContract {
            key: "validator_surface".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": { "e1": { "type": "boolean" } },
                "required": ["e1"]
            }),
        };
        let bounded = build_signal_envelope_grammar_with_think_budget(&contract, Some(300));
        let draft = bounded
            .lines()
            .find(|line| line.starts_with("draft ::="))
            .unwrap_or_default();
        // Минимум содержания: прогон по формуле max(24, B/8) + ужатый потолок;
        // нулевая альтернатива тела устранена (решение владельца 01.11.2026).
        let min = slot_min_chars(Some(300));
        assert!(
            draft.contains(&format!("think-char{{{}}} think-char{{0,{}}}", min, 300 - min)),
            "минимум содержания/ужатый потолок потеряны: {}",
            draft
        );
        assert!(
            !draft.contains("[^\\n<]"),
            "запрет переноса строки должен быть снят: {}",
            draft
        );
        // Вариант B: слот заканчивается вердиктом, а не конвертом.
        assert!(
            bounded.contains(r#"slot-1 ::= "Element 1: " "\"e1\": " bool"#),
            "вердикт-литерал слота 1 потерян: {}",
            bounded
        );
        // Непрерывный черновик (без границы) остался прежним.
        let unbounded = build_signal_envelope_grammar(&contract);
        let unbounded_draft = unbounded
            .lines()
            .find(|line| line.starts_with("draft ::="))
            .unwrap_or_default();
        assert!(
            unbounded_draft.contains("think-char*"),
            "непрерывный черновик изменён: {}",
            unbounded_draft
        );
    }

    /// Авто-потолок обязан считаться от ЭФФЕКТИВНОГО капа мышления:
    /// min(reasoning_budget, max_gen_tokens − резерв конверта). Измерено на
    /// батче 31.10.2026: кап думы 1500 токенов наступил РАНЬШЕ конверта
    /// (LFM2.5: 1491 токен думы) — потолок от одного max_gen_tokens вернул бы
    /// тот же отказ «думатель без ответа».
    #[test]
    fn auto_think_budget_respects_reasoning_cap() {
        // Проверка формулы деления на 9 черновиков (rb=1500, mgt=2048):
        // min(1500, 2048−256) = 1500 → 1500/9 = 166 ток × 2 симв = 332.
        // Боевой валидатор с 19.12.2026 имеет ОДИН общий дум-блок — его потолок
        // считается с резервом контракта (см.
        // `validator_common_think_block_auto_budget`), а не этой строкой.
        assert_eq!(auto_think_budget_chars(2048, 1500, 9), Some(332));
        // Сома: один слот — весь эффективный кап думы.
        assert_eq!(auto_think_budget_chars(2048, 1500, 1), Some(3000));
        // rb=0 — флаг не активен: эквивалент стендовой формулы.
        assert_eq!(
            auto_think_budget_chars(2048, 0, 9),
            per_draft_budget_chars(2048, 9),
            "rb=0 обязан совпадать со стендовой формулой"
        );
        assert_eq!(auto_think_budget_chars(2048, 0, 9), Some(398));
        // rb больше бюджета генерации: генерация — единственный кап.
        assert_eq!(
            auto_think_budget_chars(2048, 8000, 1),
            per_draft_budget_chars(2048, 1),
            "rb больше бюджета генерации не должен ужать потолок"
        );
        // rb уже max_gen_tokens: rb — единственный кап.
        assert_eq!(auto_think_budget_chars(2048, 1000, 2), Some(1000));
        // Ничтожный бюджет не даёт непроходимой границы — None.
        assert_eq!(auto_think_budget_chars(64, 0, 9), None);
    }

    /// Извлечь число дум-блоков из строки `drafts-block ::= draft{N}`
    /// (конвертный режим) или `drafts-block ::= draft sp slot-1 …`
    /// (слотовый режим: ОДИН общий дум-блок, затем слоты вердиктов без
    /// дум-тела).
    fn drafts_count_of(grammar: &str) -> usize {
        grammar
            .lines()
            .find(|line| line.starts_with("drafts-block ::= draft{"))
            .and_then(|line| {
                let start = "drafts-block ::= draft{".len();
                let end = line.len().saturating_sub(1);
                line.get(start..end).and_then(|n| n.parse::<usize>().ok())
            })
            .or_else(|| {
                grammar
                    .lines()
                    .find(|line| line.starts_with("drafts-block ::= draft "))
                    .map(|line| {
                        line.split_whitespace()
                            .filter(|word| *word == "draft")
                            .count()
                    })
                    .filter(|count| *count > 0)
            })
            .unwrap_or(0)
    }

    /// Число слотов вердиктов в строке `drafts-block ::= …` слотового режима:
    /// e-слоты (`slot-N`) и финальные слоты (`trail-N`) без дум-тела.
    fn verdict_slots_count_of(grammar: &str) -> usize {
        grammar
            .lines()
            .find(|line| line.starts_with("drafts-block ::="))
            .map(|line| {
                line.split_whitespace()
                    .filter(|word| word.starts_with("slot-") || word.starts_with("trail-"))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Сумма звеньев `think-char{m,n}` правила дум-блока: (суммарный минимум,
    /// суммарный потолок). Разбиение потолка на звенья ≤ лимита движка ничего
    /// не теряет — суммы обязаны равняться [минимум содержания, бюджет].
    fn think_span_of(draft: &str) -> (usize, usize) {
        let (mut lo, mut hi) = (0usize, 0usize);
        let mut rest = draft;
        while let Some(p) = rest.find("think-char{") {
            let inner = &rest[p + "think-char{".len()..];
            let close = inner.find('}').expect("закрывающая скобка квантификатора");
            let (l, h) = match inner[..close].split_once(',') {
                Some((l, h)) => (l.parse::<usize>().unwrap(), h.parse::<usize>().unwrap()),
                None => {
                    let n = inner[..close].parse::<usize>().unwrap();
                    (n, n)
                }
            };
            lo += l;
            hi += h;
            rest = &inner[close + 1..];
        }
        (lo, hi)
    }

    /// Слот отчёта обязан существовать у ЛЮБОГО контракта (инвариант ≥ 1).
    /// Enum-схемы (focus_keeper) не имеют `required` — прежнее
    /// `draft{0}` убивало отчёт: грамматика не оставляла выхода для анализа,
    /// модель шла сразу в конверт (регрессия 93e30c7; tasks/27.10.26 draft0.md).
    #[test]
    fn enum_contract_gets_one_draft_slot() {
        let contract = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({
                "type": "string",
                "enum": ["НУЖНА РУКОСТЬ", "РУКОСТЬ ИЗВЕСТНА"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&contract);
        assert_eq!(
            drafts_count_of(&grammar),
            1,
            "у enum-контракта обязан быть ровно один слот отчёта, grammar:\n{}",
            grammar
        );
        // Строковые правила — канонический блок плагина (strict_json_string_rules):
        // raw «<» в значениях запрещён — think-smuggle в значении невозможен
        // (llama.cpp#15000, лог юзера 01.11.26).
        assert!(
            grammar.contains("string-char ::= [^\"\\\\<] | escape"),
            "конвертная грамматика несёт свободный строковый класс: {}",
            grammar
        );
    }

    /// Слотовый object-контракт (валидатор и его слои): ОДИН общий дум-блок,
    /// затем слот вердикта на каждое обязательное e-поле (19.12.2026; прежде
    /// дум-тело было у каждого слота).
    #[test]
    fn slotted_contract_has_common_draft_then_verdict_slots() {
        let contract = SignalContract {
            key: "validator_surface".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": { "e1": { "type": "boolean" }, "e2": { "type": "boolean" } },
                "required": ["e1", "e2"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&contract);
        assert_eq!(
            drafts_count_of(&grammar),
            1,
            "слотовый контракт: один общий дум-блок, а не черновик на каждое required-поле"
        );
        assert_eq!(
            verdict_slots_count_of(&grammar),
            2,
            "слотовый контракт: слот вердикта на каждое required-поле"
        );
        // Якорный режим (e-контракт, решение владельца 01.11.2026): каждый слот
        // обязан начаться с метки своего элемента.
        assert!(
            grammar.contains(r#"slot-1 ::= "Element 1: " "\"e1\": " bool"#)
                && grammar.contains(r#"slot-2 ::= "Element 2: " "\"e2\": " bool"#),
            "якорные слоты потеряны: {}",
            grammar
        );
        // Минимум содержания в общем блоке (Вариант A): пустой блок невозможен
        // и без формального потолка (build_signal_envelope_grammar = None).
        assert!(
            grammar.contains(&format!("think-char{{{}}} think-char*", slot_min_chars(None))),
            "минимум содержания в теле общего блока потерян: {}",
            grammar
        );
        assert_eq!(
            grammar.matches("<think>").count(),
            1,
            "у слотового контракта ровно один think-блок: {}",
            grammar
        );
    }

    /// Формула MIN и трансформация тела слота (гейты зафиксированы ДО прогона
    /// в план-файле, 01.11.2026): нулевые альтернативы не рождаются, потолок
    /// не роняется, форма без места под минимум не ломается.
    #[test]
    fn slot_min_chars_formula_and_body_transform() {
        assert_eq!(slot_min_chars(None), 24);
        // Прежнее слотовое деление (до 19.12.2026): 9 слотов, rb=1500, mgt=2048 →
        // B=332 → max(24, 41) = 41.
        assert_eq!(slot_min_chars(Some(332)), 41);
        assert_eq!(slot_min_chars(Some(1400)), 175);
        // Потолок < 24: минимум прижат к потолку и в форму не входит.
        assert_eq!(slot_min_chars(Some(20)), 20);
        // Потолочная форма: минимум + ужатый хвост, верх не вырос.
        let bounded = "x ::= think-char{0,300}";
        assert_eq!(
            with_slot_min_body(bounded, 37),
            "x ::= think-char{37} think-char{0,263}"
        );
        // Нет места под минимум (M >= B): форма не тронута.
        assert_eq!(with_slot_min_body(bounded, 300), bounded);
        // Неограниченный хвост: минимум + прежний хвост.
        let star = "x ::= think-char*";
        assert_eq!(with_slot_min_body(star, 24), "x ::= think-char{24} think-char*");
    }

    /// Ни один production-контракт не может остаться без слота отчёта.
    #[test]
    fn all_production_contracts_have_at_least_one_draft() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let map = load_all_signal_contracts(dir);
        assert!(map.len() > 1, "контракты не прочитаны");
        for (id, contract) in &map {
            let grammar = build_signal_envelope_grammar(contract);
            assert!(
                drafts_count_of(&grammar) >= 1,
                "контракт '{}' остался без слота отчёта (draft{{0}})",
                id
            );
        }
        // soma_translator исключён из контрактов 03.11.2026 (пользовательский
        // агент): enum-пример — focus_keeper.
        for id in ["archive/focus_keeper"] {
            let contract = map.get(id).unwrap_or_else(|| panic!("контракт {} не найден", id));
            assert_eq!(
                drafts_count_of(&build_signal_envelope_grammar(contract)),
                1,
                "контракт {}: enum-схема обязана давать ровно один слот отчёта",
                id
            );
        }
        // Якорный режим (решение владельца 01.11.2026): валидатор обязан иметь
        // 9 слотов с метками Element 1..9, а не 9 свободных черновиков.
        let validator = map.get("backend/validator").expect("контракт backend/validator");
        let validator_grammar = build_signal_envelope_grammar(validator);
        for i in 1..=9 {
            assert!(
                validator_grammar.contains(&format!(r#"slot-{i} ::= "Element {i}: ""#)),
                "валидатор: якорь слота {i} потерян, grammar:\n{}",
                validator_grammar
            );
        }
    }

    /// Phase-2 JSON-only rescue-билдер остаётся без слота отчёта: там отчёт не
    /// нужен (размышления Phase 1 уже сохранены thought-сообщением).
    #[test]
    fn json_only_grammar_has_no_drafts_block() {
        let contract = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({
                "type": "string",
                "enum": ["НУЖНА РУКОСТЬ", "РУКОСТЬ ИЗВЕСТНА"]
            }),
        };
        let grammar = build_signal_envelope_json_only_grammar(&contract);
        assert!(
            !grammar.contains("drafts-block"),
            "Phase-2 билдер не должен нести слот отчёта: {}",
            grammar
        );
        // Phase-2/ретрай — прямой наследник канала smuggle: без think-блока
        // свободный «<» в значении позволял открыть <think> и сжечь бюджет
        // (лог юзера 01.11.26). Класс — канонический блок плагина.
        assert!(
            grammar.contains("string-char ::= [^\"\\\\<] | escape"),
            "Phase-2 грамматика несёт свободный строковый класс: {}",
            grammar
        );
    }

    /// Экранирование литералов внутри грамматики обязано остаться GBNF-строкой
    /// вида `"\"e1\": "` / `"\"value\""`. Проверено на движке 11.10.26: при
    /// «голом» `\"value\"` парсер llama.cpp отвечает `failed to parse grammar`,
    /// а все тесты Rust при этом остаются зелёными — грамматику проверяет только
    /// сервер. Сырой литерал здесь обязателен: повторный набор экранирования в
    /// обычной строке и породил тот самый отказ.
    ///
    /// С 01.11.2026 (Вариант B) у e-контрактов конверта нет — тот же класс
    /// опасности переехал в вердикт-литералы слотов, поэтому для слоёв воронки
    /// проверяется экранирование `"\"eN\": "`, а конвертный литерал — на не-e
    /// контракте.
    #[test]
    fn value_key_escaping_survives() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("корень проекта")
            .join("agents")
            .join("psychotherapist")
            .join("signals");
        let layer_keys: &[(&str, &[&str])] = &[
            ("experiments/validator_surface", &["e1", "e2", "e6", "e7"]),
            ("experiments/validator_facade", &["e4", "e5", "e8", "e9"]),
            ("experiments/validator_core", &["e3"]),
        ];
        for (id, keys) in layer_keys {
            let contract = load_signal_contract(&dir, id).expect("контракт прочитан");
            let grammar = build_signal_envelope_grammar(&contract);
            for key in *keys {
                let verdict_literal = format!(r#""\"{}\": ""#, key);
                assert!(
                    grammar.contains(&verdict_literal),
                    "экранирование вердикт-литерала {} сломано в грамматике слоя {}, grammar:\n{}",
                    verdict_literal,
                    id,
                    grammar
                );
            }
        }
        // Конвертная ветка жива для не-e контрактов — там прежний литерал `"\"value\""`.
        // (soma_translator исключён из контрактов 03.11.2026; enum-пример — focus_keeper.)
        let enum_contract = load_signal_contract(&dir, "archive/focus_keeper").expect("контракт прочитан");
        let enum_grammar = build_signal_envelope_grammar(&enum_contract);
        assert!(
            enum_grammar.contains(
                r#"arguments-json ::= "{" sp key-field "," sp "\"value\"" sp ":" sp value-field sp "}""#
            ),
            "экранирование ключа value сломано в конвертной грамматике, grammar:\n{}",
            enum_grammar
        );
    }

    /// Слои воронки НЕ объявляют потолок черновика — по решению владельца
    /// бюджет берётся из конфига пользователя (`max_gen_tokens`), и модель
    /// должна уложиться в него сама. Прежняя цифра 1400 пришла из свипа на
    /// gemma-4-12B для ОДНОГО черновика на слой (`tasks/02.10.26 …md`, строка
    /// 237) и к этой конфигурации отношения не имела.
    ///
    /// Явный тест, а не «молча убрали»: если кто-то вернёт цифру в заголовок,
    /// грамматика снова начнёт резать черновик не по бюджету пользователя.
    #[test]
    fn funnel_layer_agents_declare_no_think_budget() {
        let agents_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("корень проекта")
            .join("agents");
        let agents = crate::domain::agent_manager::load_agents(&agents_dir).expect("агенты прочитаны");
        // Плоская форма — та же граница из конфига, что и у слоёв: иначе плоский
        // вариант мерился бы на другом бюджете и сравнение было бы бессмысленным.
        for id in ["experiments/validator_surface", "experiments/validator_facade", "experiments/validator_core", "experiments/validator_flat"] {
            let agent = agents
                .iter()
                .find(|agent| agent.local_id() == id)
                .unwrap_or_else(|| panic!("агент слоя {} не найден", id));
            assert_eq!(
                agent.think_budget_chars, None,
                "у слоя {} в заголовке появился think_budget: {:?} — бюджет должен идти \
                 из конфига пользователя, иначе грамматика режет черновик не по нему",
                id,
                agent.think_budget_chars
            );
        }
        // Плоский валидатор (19.12.2026, ТЗ спеца R5): явного потолка в
        // заголовке НЕТ — один общий дум-блок, бюджет из конфига пользователя
        // (авто-потолок при одном дум-блоке). Прежние 350 на каждый из 9
        // слотов резали мысль посреди слова на каждом элементе.
        let plain = agents
            .iter()
            .find(|agent| agent.id == "psychotherapist/backend/validator")
            .expect("плоский валидатор не найден");
        assert_eq!(
            plain.think_budget_chars, None,
            "think_budget плоского валидатора вернулся в заголовок: {:?} — один общий дум-блок \
             живёт на авто-потолке от бюджета пользователя",
            plain.think_budget_chars
        );
    }

    #[test]
    fn envelope_schema_is_inline_and_strict() {
        let contract = SignalContract {
            key: "destructor_type".to_string(),
            value_schema: serde_json::json!({ "type": "string", "pattern": "^[1-9]$" }),
        };
        let schema = build_signal_envelope_schema(&contract);
        assert_eq!(schema["properties"]["tool"]["const"], serde_json::json!("emit_signal"));
        assert_eq!(schema["properties"]["arguments"]["properties"]["key"]["const"], serde_json::json!("destructor_type"));
        assert_eq!(schema["properties"]["arguments"]["properties"]["value"]["pattern"], serde_json::json!("^[1-9]$"));
        // Без $ref — вложенные $ref ломаются в llama.cpp (#8073)
        assert!(serde_json::to_string(&schema).unwrap().contains("$ref") == false);
        assert_eq!(schema["required"], serde_json::json!(["tool", "arguments"]));
        assert_eq!(schema["properties"]["arguments"]["required"], serde_json::json!(["key", "value"]));
    }

    #[test]
    fn all_contracts_are_loadable() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let map = load_all_signal_contracts(dir);
        // Число контрактов растёт вместе с агентами: проверяем не количество, а
        // то, что каждый объявленный агент читается. Счётчик «5 сигналов» устарел
        // с появлением трёх слоёв воронки и молчал бы о битом контракте.
        for agent in [
            "backend/validator",
            "experiments/validator_flat",
            "experiments/validator_surface",
            "experiments/validator_facade",
            "experiments/validator_core",
            "archive/focus_keeper",
            // soma_translator исключён 03.11.2026: пользовательский агент
            // (расшифровка в чат), рукость — факт handedness, не сигнал.
            // destructor_detector исключён 11.11.2026: архивный агент, контракт
            // удалён из root.schema.json (владелец).
        ] {
            assert!(
                map.contains_key(agent),
                "контракт агента '{}' не читается из {}",
                agent,
                path.display()
            );
        }
    }

    #[test]
    fn extract_signal_value_from_text_enum() {
        let c = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({ "type": "string", "enum": ["НУЖНА РУКОСТЬ", "РУКОСТЬ ИЗВЕСТНА"] }),
        };
        // Точное совпадение enum-значения в тексте → извлекается.
        assert_eq!(
            extract_signal_value_from_text(&c, "разбор готов. РУКОСТЬ ИЗВЕСТНА, правая сторона — Мать"),
            Some(serde_json::json!("РУКОСТЬ ИЗВЕСТНА"))
        );
        // Нет точного совпадения enum → None (fallback не спасает).
        assert_eq!(
            extract_signal_value_from_text(&c, "биологический левша, анализ завершён"),
            None
        );
        assert_eq!(
            extract_signal_value_from_text(&c, "просто текст без маркеров"),
            None
        );
    }

    #[test]
    fn extract_signal_value_from_text_object_enum() {
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "missing_data": { "type": "string", "enum": ["не найдено", "есть"] },
                    "e1": { "type": "boolean" }
                }
            }),
        };
        // Пара с ключом → извлекается (enum-свойство, значение из списка).
        assert_eq!(
            extract_signal_value_from_text(&c, "Вердикт: \"missing_data\": \"не найдено\""),
            Some(serde_json::json!({ "missing_data": "не найдено" }))
        );
        // Значение в прозе БЕЗ ключа — не извлекается (голый contains
        // запрещён: изготовлял сигнал из шума текста, кейс 1794163621028).
        assert_eq!(
            extract_signal_value_from_text(&c, "Дефицит: элемент 3 не найдено"),
            None
        );
        // Пара с ключом, но значение НЕ из enum — не извлекается.
        assert_eq!(
            extract_signal_value_from_text(&c, "\"missing_data\": \"частично\""),
            None
        );
        // bool-свойство по ключу.
        assert_eq!(
            extract_signal_value_from_text(&c, "\"e1\": false"),
            Some(serde_json::json!({ "e1": false }))
        );
    }

    #[test]
    fn fallback_does_not_fabricate_from_noise_text() {
        // Регресс кейса 1794163621028: модель вернула вердикт-текст
        // («**Element 1:** …») вместо emit_signal; старый contains ловил
        // «1» из «Element 1» как floor0_type/floor1_type, а e-поля терялись.
        // Шум без ключевых пар → None (сигнал не изготавливается).
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "required": [
                    "e1", "e2", "e3", "e4", "e5", "e6", "e7", "e8", "e9",
                    "floor0_type", "floor1_type", "target"
                ],
                "properties": {
                    "e1": { "anyOf": [{ "type": "string", "maxLength": 200 }, { "const": false }] },
                    "e2": { "anyOf": [{ "type": "string", "maxLength": 200 }, { "const": false }] },
                    "e3": { "anyOf": [{ "type": "string", "maxLength": 200 }, { "const": false }] },
                    "floor0_type": { "type": "string", "enum": ["1","2","3","4","5","6","7","8","9"] },
                    "floor1_type": { "type": "string", "enum": ["1","2","3","4","5","6","7","8","9"] },
                    "target": { "type": "string", "minLength": 1, "maxLength": 160 }
                }
            }),
        };
        let noise = "**Element 1:** Характеристика 3. Тип 7, глубинный. Этаж 1 — паттерн.";
        assert_eq!(extract_signal_value_from_text(&c, noise), None);
    }

    #[test]
    fn fallback_requires_full_required_set() {
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "required": ["floor0_type", "floor1_type", "target"],
                "properties": {
                    "floor0_type": { "type": "string", "enum": ["1","2","3","4","5","6","7","8","9"] },
                    "floor1_type": { "type": "string", "enum": ["1","2","3","4","5","6","7","8","9"] },
                    "target": { "type": "string", "minLength": 1, "maxLength": 160 }
                }
            }),
        };
        // Полный набор пар → полный сигнал.
        let full = "Итог: \"floor0_type\": \"7\", \"floor1_type\": \"2\", \"target\": \"потеря контроля\".";
        assert_eq!(
            extract_signal_value_from_text(&c, full),
            Some(serde_json::json!({
                "floor0_type": "7",
                "floor1_type": "2",
                "target": "потеря контроля"
            }))
        );
        // Тот же набор минус одна пара (нет target) → None: частичный
        // сигнал не изготавливается (§00.2).
        let partial = "\"floor0_type\": \"7\", \"floor1_type\": \"2\".";
        assert_eq!(extract_signal_value_from_text(&c, partial), None);
    }

    #[test]
    fn extract_signal_value_from_text_pattern() {
        let c = SignalContract {
            key: "destructor_type".to_string(),
            value_schema: serde_json::json!({ "type": "string", "pattern": "^[1-9]$" }),
        };
        assert_eq!(
            extract_signal_value_from_text(&c, "тип деструктора равен 7, глубинный"),
            Some(serde_json::json!("7"))
        );
        assert_eq!(
            extract_signal_value_from_text(&c, "нет цифр"),
            None
        );
    }

    #[test]
    fn validate_signal_value_rejects_missing_required_fields() {
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "e1": { "type": "boolean" },
                    "e2": { "type": "boolean" }
                },
                "required": ["e1", "e2"]
            }),
        };
        // Искажённая форма (старое поле verdict вместо eX) — ошибка.
        assert!(validate_signal_value(&c, &serde_json::json!({ "verdict": "ДАННЫХ ДОСТАТОЧНО" })).is_err());
        // Пустое значение без обязательных полей — тоже ошибка.
        assert!(validate_signal_value(&c, &serde_json::Value::Object(serde_json::Map::new())).is_err());
        // Корректная форма проходит.
        assert!(validate_signal_value(&c, &serde_json::json!({ "e1": true, "e2": false })).is_ok());

        // Поле из properties ВНЕ required (кодо-вычислимое, напр. floor2_type
        // валидатора) может отсутствовать: эмиттер не обязан его выдавать, а
        // грамматика контракта его выпустить запрещает. Требование такого поля
        // порождало структурно неразрешимый ретрай-цикл (инцидент 03.11.2026).
        let c_code_field = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "e1": { "type": "boolean" },
                    "floor2_type": { "type": "string" }
                },
                "required": ["e1"]
            }),
        };
        assert!(validate_signal_value(&c_code_field, &serde_json::json!({ "e1": true })).is_ok());
        // Обязательное поле отсутствует — по-прежнему ошибка.
        assert!(validate_signal_value(&c_code_field, &serde_json::json!({})).is_err());
    }

    #[test]
    fn envelope_schema_is_inline_and_requires_all_fields() {
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "e1": { "type": "boolean" },
                    "e2": { "type": "boolean" }
                },
                "required": ["e1", "e2"]
            }),
        };
        let schema = build_signal_envelope_schema(&c);
        // Конверт больше не несёт поле thought (размышления — в Phase 1);
        // value защищён обязательными полями контракта.
        assert_eq!(schema["properties"]["tool"]["const"], serde_json::json!("emit_signal"));
        assert!(schema["properties"].get("thought").is_none(), "поле thought убрано из конверта");
        assert_eq!(
            schema["properties"]["arguments"]["properties"]["value"]["required"],
            serde_json::json!(["e1", "e2"])
        );
        assert_eq!(
            schema["properties"]["arguments"]["properties"]["value"]["additionalProperties"],
            serde_json::json!(false)
        );
    }

    #[test]
    fn hybrid_grammar_contains_think_tags_and_json() {
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "e1": { "type": "boolean" },
                    "e2": { "type": "boolean" },
                    "missing_data": { "type": "string" }
                },
                "required": ["e1", "e2"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);
        // Грамматика ОБЯЗАНА содержать think-блок (Method 3 из docs/gbnf.md).
        // Обязательные e-поля — слотовый контракт: ОДИН общий think-блок и слот
        // вердикта на каждое из двух полей (не один слот на весь слой).
        assert!(grammar.contains("<think>"), "грамматика должна содержать <think>");
        assert!(grammar.contains("</think>"), "грамматика должна содержать </think>");
        assert!(grammar.contains("drafts-block"), "грамматика должна содержать правило drafts-block");
        assert!(
            grammar.contains("drafts-block ::= draft sp slot-1 sp slot-2"),
            "два обязательных e-поля контракта — общий дум-блок и два слота через sp: {}",
            grammar
        );
        // Конверт больше не несёт поле thought (размышления — Phase 1).
        assert!(!grammar.contains("thought-field"), "поле thought убрано из конверта");
        // Грамматика ОБЯЗАНА содержать ключи сигнала — как вердикт-литералы слотов
        assert!(
            grammar.contains(r#""\"e1\": ""#) && grammar.contains(r#""\"e2\": ""#),
            "вердикт-литералы e1/e2 потеряны: {}",
            grammar
        );
        // Вариант B (01.11.2026): для e-контрактов конверт УСТРАНЁН — канал
        // «угадать всё в конце» закрыт грамматически, значение собирается из
        // слотов кодом. Его отсутствие — конструктивное свойство, а не деталь.
        assert!(
            !grammar.contains("arguments-json") && !grammar.contains("emit_signal"),
            "у e-контракта не должно быть конверта (вердикты живут в слотах): {}",
            grammar
        );
    }

    #[test]
    fn hybrid_grammar_for_validator_contract() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        let grammar = build_signal_envelope_grammar(&c);
        // Все 9 элементов должны быть в грамматике
        for i in 1..=9 {
            let key = format!("e{}", i);
            assert!(grammar.contains(&key), "грамматика должна содержать {}", key);
        }
        // think-блок (Method 3) обязателен
        assert!(grammar.contains("<think>") && grammar.contains("</think>"), "должен быть think-блок");
    }

    /// Регрессия: грамматика для boolean-полей (eX) ОБЯЗАНА
    /// содержать определение правила `bool`, иначе llama-server падает с
    /// "Undefined rule identifier 'bool'" (HTTP 400).
    #[test]
    fn validator_grammar_defines_bool_rule() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        let grammar = build_signal_envelope_grammar(&c);
        // Правило `bool` ДОЛЖНО быть определено (а не только json-bool)
        assert!(
            grammar.contains("bool ::="),
            "грамматика должна содержать определение правила `bool`, grammar:\n{}",
            grammar
        );
        // При этом `bool` не должен быть частью другого имени правила (json-bool и т.д.)
        // Проверяем что `bool ::=` стоит отдельной(rule definition)
        assert!(
            grammar.lines().any(|l| l.trim_start().starts_with("bool ::=")),
            "правило `bool` должно быть отдельной строкой (rule definition), grammar:\n{}",
            grammar
        );
    }

    // ═══════════════════════════════════════════════════════════════════
    // Вариант B (01.11.2026): слотовые вердикты — детекция и сборка
    // ═══════════════════════════════════════════════════════════════════

    /// Слотовым контрактом считается контракт, у которого обязательные поля —
    /// boolean-элементы `e<N>` подряд, плюс (02.11.2026) допустимые ФИНАЛЬНЫЕ
    /// строковые поля после них. Конвертные формы (enum/pattern, не-e boolean,
    /// перемешанные поля) не должны распознаваться как слотовые.
    #[test]
    fn slot_verdict_contract_detection() {
        let slot = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": { "e1": { "type": "boolean" }, "e2": { "type": "boolean" } },
            "required": ["e1", "e2"]
        });
        assert!(is_slot_verdict_contract(&slot));

        // e-поле + ФИНАЛЬНОЕ строковое поле (floor0_type/floor1_type у
        // валидатора, 02.11.2026) — слотовый контракт с финальным слотом
        // без дум-тела.
        let mixed = serde_json::json!({
            "type": "object",
            "properties": { "e1": { "type": "boolean" }, "note": { "type": "string" } },
            "required": ["e1", "note"]
        });
        assert!(is_slot_verdict_contract(&mixed));

        // Вердикт-текст (union string{1..maxLength} | false) вместо буля —
        // тоже слотовый контракт (05.11.2026, боевой вид валидатора).
        let union = serde_json::json!({
            "type": "object",
            "properties": {
                "e1": { "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 200 }, { "const": false }] }
            },
            "required": ["e1"]
        });
        assert!(is_slot_verdict_contract(&union));

        // Union без maxLength: форма не ограничена схемой — план не строится
        // (честное падение в конвертный путь), а не безлимитный вердикт.
        let union_unbounded = serde_json::json!({
            "type": "object",
            "properties": {
                "e1": { "anyOf": [{ "type": "string" }, { "const": false }] }
            },
            "required": ["e1"]
        });
        assert!(!is_slot_verdict_contract(&union_unbounded));

        // Не-e поле (boolean) — конвертный контракт.
        let not_e = serde_json::json!({
            "type": "object",
            "properties": { "field_a": { "type": "boolean" } },
            "required": ["field_a"]
        });
        assert!(!is_slot_verdict_contract(&not_e));

        // Перемешивание: строковое поле МЕЖДУ e-полями — конвертный контракт
        // (финальные слоты допустимы только после ВСЕХ e-полей).
        let interleaved = serde_json::json!({
            "type": "object",
            "properties": {
                "e1": { "type": "boolean" },
                "note": { "type": "string" },
                "e2": { "type": "boolean" }
            },
            "required": ["e1", "note", "e2"]
        });
        assert!(!is_slot_verdict_contract(&interleaved));

        // Enum — конвертный.
        let enum_schema = serde_json::json!({ "type": "string", "enum": ["А", "Б"] });
        assert!(!is_slot_verdict_contract(&enum_schema));

        // Пустой required — не слотовый.
        let empty = serde_json::json!({ "type": "object", "required": [] });
        assert!(!is_slot_verdict_contract(&empty));
    }

    /// Пара боевого валидатора (план спеца 13.11.2026): `eN` boolean +
    /// `eN_text` string — два канала вердикта одного слота. Сборка атомарна по
    /// паре, курсор проходит ОБА канала; needle `"e1"` (с закрывающей
    /// кавычкой) не матчится в `"e1_text"`.
    #[test]
    fn pair_slots_assemble_bool_and_text_atomically() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "e1": { "type": "boolean" },
                "e1_text": { "type": "string", "minLength": 0, "maxLength": 200 },
                "e2": { "type": "boolean" },
                "e2_text": { "type": "string", "minLength": 0, "maxLength": 200 },
                "pattern_vector": { "type": "string", "enum": ["none", "Core 5 | Protection 7 | Symptom 1"] },
                "target": { "type": "string", "minLength": 1, "maxLength": 160 }
            },
            "required": ["e1", "e1_text", "e2", "e2_text", "pattern_vector", "target"]
        });
        assert!(is_slot_verdict_contract(&schema), "пары — слотовый контракт");
        // 19.12.2026: дум-блок один общий — у пар и у enum-слота вектора
        // собственного дум-тела нет.
        assert_eq!(think_slot_count(&schema), 1, "у слотового контракта один общий дум-блок");

        // Боевой формат (19.12.2026): общий think-блок впереди, за ним слоты
        // без дум-тела. В ДУМЕ — метки слотов и цитаты формата (модель
        // проговаривает план): они не источник вердикта. Метка `Element 2: `
        // внутри думы не становится якорем слота 2 — якорь слота 1 стоит раньше
        // неё, вердикт ищется после общего `</think>`. e1=true с текстом,
        // e2=false с ПУСТЫМ текстом (легальная минимальная форма при false).
        let common = "<think>план: Element 2: подтверждений нет; черновик \"e2\": true, \"e2_text\": \"нет\" — не итог</think>\n\
                     Element 1: \"e1\": true, \"e1_text\": \"сопротивлялся и застрял\"\n\
                     Element 2: \"e2\": false, \"e2_text\": \"\"\n\
                     Pattern vector: \"pattern_vector\": \"none\"\n\
                     Target: \"target\": \"тупик\"";
        assert_eq!(
            assemble_slot_signal_value(&schema, common),
            Some(serde_json::json!({
                "e1": true,
                "e1_text": "сопротивлялся и застрял",
                "e2": false,
                "e2_text": "",
                "pattern_vector": "none",
                "target": "тупик"
            })),
            "общий think-блок: вердикты берутся из слотов ПОСЛЕ него"
        );
        // Метка `Element 1: ` в думе ЯКОРЬ слота 1: вердикт — первый за общим
        // `</think>` (цитата `\"e1\": true` внутри думы не перехватывает).
        let label_in_think = "<think>Element 1: смотрю, вот формат: \"e1\": true, \"e1_text\": \"черновик\"</think>\n\
                              Element 1: \"e1\": false, \"e1_text\": \"\"\n\
                              Element 2: \"e2\": true, \"e2_text\": \"прямо назвал правило\"\n\
                              Pattern vector: \"pattern_vector\": \"none\"\n\
                              Target: \"target\": \"тупик\"";
        assert_eq!(
            assemble_slot_signal_value(&schema, label_in_think),
            Some(serde_json::json!({
                "e1": false,
                "e1_text": "",
                "e2": true,
                "e2_text": "прямо назвал правило",
                "pattern_vector": "none",
                "target": "тупик"
            })),
            "метка слота внутри общей думы не должна сдвинуть вердикт"
        );

        // Прежний формат (дума в слоте, до 19.12.2026) собирается тем же
        // правилом: якорь слота — первый `</think>` ПОСЛЕ метки. Сессии и
        // облачные ответы старого вида остаются читаемыми.
        let full = "Element 1: <think>разбор</think> \"e1\": true, \"e1_text\": \"сопротивлялся и застрял\"\n\
                    Element 2: <think>подтверждений нет</think> \"e2\": false, \"e2_text\": \"\"\n\
                    Pattern vector: <think>ядро не вскрыто</think> \"pattern_vector\": \"none\"\n\
                    Target: \"target\": \"тупик\"";
        assert_eq!(
            assemble_slot_signal_value(&schema, full),
            Some(serde_json::json!({
                "e1": true,
                "e1_text": "сопротивлялся и застрял",
                "e2": false,
                "e2_text": "",
                "pattern_vector": "none",
                "target": "тупик"
            })),
            "формат с думой в слоте обязан собираться прежним правилом"
        );

        // Bool есть, текста нет → пара атомарна: e1/e1_text оба в missing,
        // value=None (половина пары — изготовление отсутствующего канала).
        let no_text = "Element 1: разбор, \"e1\": true\nTarget: \"target\": \"тупик\"";
        let diag = assemble_slot_signal_value_diag(&schema, no_text);
        assert_eq!(diag.value, None);
        assert!(
            diag.missing.iter().any(|m| m.contains("e1_text")),
            "missing обязан назвать текстовый канал пары: {:?}",
            diag.missing
        );

        // Упомянут ТОЛЬКО текст `"e1_text"` без bool-вердикта — needle `"e1"`
        // (с закрывающей кавычкой) НЕ сматчится в `"e1_text"`: bool-канал
        // честно в missing, текстовый канал не выдаётся за решение.
        let only_text =
            "Element 1: разбор, \"e1_text\": \"сопротивлялся\"\nTarget: \"target\": \"тупик\"";
        let diag2 = assemble_slot_signal_value_diag(&schema, only_text);
        assert_eq!(diag2.value, None, "текст без bool-вердикта — пара не собирается");
        assert!(
            diag2.missing.iter().any(|m| m.contains("e1:") && m.contains("true|false")),
            "missing обязан назвать bool-канал пары: {:?}",
            diag2.missing
        );
    }

    /// Shape-проверка пар в validate_signal_value (план спеца 13.11.2026):
    /// `eN` — только bool, `eN_text` — только строка (пустая легальна).
    /// Строка-заглушка в канале решения или число в тексте — честная ошибка
    /// эмиттеру на retry.
    #[test]
    fn validate_signal_value_pair_shape() {
        let contract = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "e1": { "type": "boolean" },
                    "e1_text": { "type": "string", "minLength": 0, "maxLength": 200 },
                    "target": { "type": "string", "minLength": 1, "maxLength": 160 }
                },
                "required": ["e1", "e1_text", "target"]
            }),
        };
        // Корректная пара (пустой текст при false) — Ok.
        assert_eq!(
            validate_signal_value(
                &contract,
                &serde_json::json!({ "e1": false, "e1_text": "", "target": "тупик" })
            ),
            Ok(())
        );
        // Строка-заглушка в канале решения — Err (тот самый баг №2).
        assert!(validate_signal_value(
            &contract,
            &serde_json::json!({ "e1": "Пока не выявлено", "e1_text": "", "target": "тупик" })
        )
        .is_err());
        // Число в текстовом канале — Err.
        assert!(validate_signal_value(
            &contract,
            &serde_json::json!({ "e1": true, "e1_text": 42, "target": "тупик" })
        )
        .is_err());
        // Отсутствующий текст пары — Err о недостающем поле.
        assert!(validate_signal_value(
            &contract,
            &serde_json::json!({ "e1": true, "target": "тупик" })
        )
        .is_err());
    }

    /// Сборка значения из слотовых вердиктов: первое `"e<N>": true|false` на
    /// каждый required-ключ; упоминание ключа в мысли без буля после двоеточия
    /// пропускается; недостающий ключ → None (сигнал не собран, работают
    /// штатные ретраи формата).
    #[test]
    fn assemble_slot_signal_value_from_slots() {
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": { "e1": { "type": "boolean" }, "e2": { "type": "boolean" } },
            "required": ["e1", "e2"]
        });
        let text = "Element 1: разбор первого элемента, цитата найдена, \"e1\": true\n\
                    Element 2: подтверждений нет, must_not_be совпал, \"e2\": false";
        assert_eq!(
            assemble_slot_signal_value(&schema, text),
            Some(serde_json::json!({ "e1": true, "e2": false }))
        );

        // Упоминание ключа без буля после двоеточия (в prose/мысли) пропускается.
        let single = serde_json::json!({
            "type": "object",
            "properties": { "e1": { "type": "boolean" } },
            "required": ["e1"]
        });
        let with_prose = "Element 1: ключ \"e1\" обсуждается без решения, итог: \"e1\": false";
        assert_eq!(
            assemble_slot_signal_value(&single, with_prose),
            Some(serde_json::json!({ "e1": false }))
        );

        // Второй ключ не найден → None.
        let partial = "Element 1: разбор, \"e1\": true";
        assert_eq!(assemble_slot_signal_value(&schema, partial), None);

        // Мусорный текст → None.
        assert_eq!(
            assemble_slot_signal_value(&schema, "модель ушла в мысли и не ответила"),
            None
        );

        // Не-слотовый контракт из слотов не собирается вовсе.
        let enum_schema = serde_json::json!({ "type": "string", "enum": ["А", "Б"] });
        assert_eq!(
            assemble_slot_signal_value(&enum_schema, "\"e1\": true \"e2\": false"),
            None
        );
    }

    /// Diag-ядро (P0, 09.11.2026): провал слотовой сборки возвращает ПРИЧИНЫ по
    /// каждому слоту (нет якоря / вердикт не распознан), а `value` остаётся None —
    /// семантика атомарности прежняя. Раньше провал был тихим `None`: guard
    /// ретраил вслепую, недостающие слоты нигде не сохранялись.
    #[test]
    fn assemble_slot_signal_value_diag_reports_missing_slots() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "e1": { "type": "boolean" },
                "e2": { "type": "boolean" },
                "target": { "type": "string", "minLength": 1, "maxLength": 160 }
            },
            "required": ["e1", "e2", "target"]
        });

        // Полный ответ: value собран, причин нет; обёртка согласована с ядром.
        let full = "Element 1: разбор, \"e1\": true\nElement 2: разбор, \"e2\": false\nTarget: \"target\": \"тупик\"";
        let diag_full = assemble_slot_signal_value_diag(&schema, full);
        assert!(diag_full.missing.is_empty(), "{:?}", diag_full.missing);
        assert_eq!(
            diag_full.value,
            Some(serde_json::json!({ "e1": true, "e2": false, "target": "тупик" }))
        );
        assert_eq!(assemble_slot_signal_value(&schema, full), diag_full.value);

        // Попытка-1 (кейс dots, 09.11.2026): проза с якорями, но БЕЗ
        // машиночитаемых пар «ключ»: вердикт — названы ВСЕ причины, value=None.
        let prose = "Element 1: Проверка подтверждена\nElement 2: не вижу подтверждений";
        let diag = assemble_slot_signal_value_diag(&schema, prose);
        assert_eq!(diag.value, None);
        assert!(
            diag.missing.iter().any(|m| m.contains("e1") && m.contains("вердикт")),
            "{:?}",
            diag.missing
        );
        assert!(
            diag.missing.iter().any(|m| m.contains("e2") && m.contains("вердикт")),
            "{:?}",
            diag.missing
        );
        assert!(
            diag.missing.iter().any(|m| m.contains("target") && m.contains("нет якоря")),
            "{:?}",
            diag.missing
        );
    }

    /// Финальные слоты (floor0_type/floor1_type, 02.11.2026): строковые
    /// вердикты собираются ПОСЛЕ якорей меток `Floor0 type: `/`Floor1 type: `.
    /// С 19.12.2026 собственного дум-тела у слотов нет — один общий think-блок
    /// впереди; ответ прежнего формата (дума в каждом слоте) собирается тем же
    /// правилом: вердикт после `</think>` своего слота, цитата формата
    /// `"floor0_type": "…"` в думе перехватчиком не даёт (тело запрещает
    /// `</think` внутри). Облачный ответ без think-тегов собирается от самой
    /// метки. Пропуск вердикта (грамматика не применялась) → None.
    #[test]
    fn assemble_slot_signal_value_with_trailing_floor_types() {
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "e1": { "type": "boolean" },
                "e2": { "type": "boolean" },
                "floor0_type": { "type": "string", "enum": ["1", "2", "3"] },
                "floor1_type": { "type": "string", "enum": ["1", "2", "3"] }
            },
            "required": ["e1", "e2", "floor0_type", "floor1_type"]
        });
        // Боевой формат (19.12.2026): общий think-блок с метками и цитатами
        // формата внутри, затем слоты без дум-тела.
        let common = "<think>Element 1: цитата найдена; Floor0 type: это не Ядро-3, а Ядро-1; формат: \"floor0_type\": \"9\" — так НЕ отвечать</think>\n\
                      Element 1: \"e1\": true\n\
                      Element 2: \"e2\": false\n\
                      Floor0 type: \"floor0_type\": \"1\"\n\
                      Floor1 type: \"floor1_type\": \"7\"";
        assert_eq!(
            assemble_slot_signal_value(&schema, common),
            Some(serde_json::json!(
                { "e1": true, "e2": false, "floor0_type": "1", "floor1_type": "7" }
            )),
            "общий think-блок: вердикты всех слотов берутся после него, а не из цитат в думе"
        );

        // Прежний формат (дума в каждом слоте) — собирается тем же правилом.
        let text = "Element 1: <think>разбор, цитата найдена</think> \"e1\": true\n\
                    Element 2: <think>повтора нет</think> \"e2\": false\n\
                    Шаг 2: думаю про floor1_type, вот формат: \"floor1_type\": \"9\"\n\
                    Floor0 type: <think>это не Ядро-3, а Ядро-1; формат: \"floor0_type\": \"9\" — так НЕ отвечать</think> \"floor0_type\": \"1\"\n\
                    Floor1 type: <think>Защита-2 по элементам 2/5/8</think> \"floor1_type\": \"7\"";
        assert_eq!(
            assemble_slot_signal_value(&schema, text),
            Some(serde_json::json!(
                { "e1": true, "e2": false, "floor0_type": "1", "floor1_type": "7" }
            )),
            "вердикты берутся из финальных слотов ПОСЛЕ закрытия их думы, а не из цитат формата в дум-теле"
        );

        // Облачный ответ: think-тегов нет — вердикт ищется от самой метки.
        let cloud = "Element 1: разбор \"e1\": true\n\
                     Element 2: разбор \"e2\": false\n\
                     Floor0 type: \"floor0_type\": \"1\"\n\
                     Floor1 type: \"floor1_type\": \"7\"";
        assert_eq!(
            assemble_slot_signal_value(&schema, cloud),
            Some(serde_json::json!(
                { "e1": true, "e2": false, "floor0_type": "1", "floor1_type": "7" }
            )),
            "ответ без think-тегов (облако) собирается от меток"
        );

        // Вердикта финального слота нет → None (штатный ретрай формата).
        let no_trailing = "Element 1: разбор, \"e1\": true\nElement 2: разбор, \"e2\": false";
        assert_eq!(assemble_slot_signal_value(&schema, no_trailing), None);
    }

    /// Вердикт-тексты (05.11.2026): e-слот union думает, закрывает `</think>`
    /// и пишет строковый вердикт или `false`. Сборка берёт вердикт ПОСЛЕ
    /// закрытия думы своего слота (цитата формата `"e1": true` внутри думы
    /// перехватчика не даёт); экран `\u003c` декодируется до литерала «<»
    /// (грамматика запрещает raw «<» в строках).
    #[test]
    fn assemble_slot_signal_value_union_verdict_texts() {
        let union_field = serde_json::json!({
            "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 200 }, { "const": false }]
        });
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "e1": union_field, "e2": union_field },
            "required": ["e1", "e2"]
        });
        let text = "Element 1: <think>проверка критерия; формат: \"e1\": true — так НЕ отвечать</think> \"e1\": \"Спазм лба и висков: зажим держит тревогу без разрядки\"\n\
                    Element 2: <think>повтора нет</think> \"e2\": false";
        assert_eq!(
            assemble_slot_signal_value(&schema, text),
            Some(serde_json::json!({
                "e1": "Спазм лба и висков: зажим держит тревогу без разрядки",
                "e2": false
            })),
            "вердикт-текст берётся после закрытия думы своего слота; цитата формата в думе не перехватывает"
        );

        // Экран `\u003c` декодируется до литерала «<». Сборка тотальна по
        // плану слотов (required e1+e2) — вход обязан содержать оба слота.
        let escaped = "Element 1: <think>разбор</think> \"e1\": \"вдох \\u003c выдох по длительности\"\n\
                       Element 2: <think>повтора нет</think> \"e2\": false";
        assert_eq!(
            assemble_slot_signal_value(&schema, escaped),
            Some(serde_json::json!({ "e1": "вдох < выдох по длительности", "e2": false })),
            "экран строки обязан декодироваться, а не доходить до карточки литералом"
        );

        // Прогрессирующий курсор: цитата ЧУЖОГО слота целиком (метка + дума +
        // вердикт) внутри думы слота 1 не перехватывает сборку — поиск слота 2
        // начинается после вердикта слота 1.
        let quoted_next = "Element 1: <think>цитата: Element 2: <think>fake</think> \"e2\": true</think> \"e1\": \"вердикт один\"\n\
                           Element 2: <think>разбор</think> \"e2\": false";
        assert_eq!(
            assemble_slot_signal_value(&schema, quoted_next),
            Some(serde_json::json!({ "e1": "вердикт один", "e2": false })),
            "цитата чужого слота в думе не должна становиться якорем или вердиктом"
        );
    }

    /// Резерв конверта из контракта (05.11.2026): вердикт-тексты занимают
    /// заметно больше фикс-константы ENVELOPE_TOKENS=256, поэтому потолки
    /// думы обязаны считать место под слоты из схемы — иначе заполнение по
    /// грамматике упирается в max_gen_tokens («дума съела конверт»).
    #[test]
    fn contract_envelope_tokens_scales_with_verdict_texts() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let validator = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        let reserve = contract_envelope_tokens(&validator.value_schema);
        assert!(
            reserve > crate::infra::ENVELOPE_TOKENS,
            "вердикт-тексты (9×200 симв + target 160) обязаны дать резерв больше фикс-константы: {}",
            reserve
        );
        // Боевой потолок думы от резерва КОНТРАКТА строже прежней формулы от
        // константы: место под слоты вычитается из бюджета генерации. Сравнение
        // по СУММЕ на весь разбор (с 19.12.2026 дум-блок один общий): прежняя
        // формула без резерва давала (2048−256)/9 × 2 = 398 симв. на слот,
        // 3582 на все девять.
        let budget = contract_think_budget(2048, &validator.value_schema);
        let legacy_total = per_draft_budget_chars(2048, 9).expect("прежний потолок слота") * 9;
        assert!(
            budget.is_some() && budget.unwrap() < legacy_total,
            "бюджет с резервом контракта ({budget:?}) обязан быть строже прежней суммы ({legacy_total})"
        );
        // Булев слотовый контракт (слои-стенды) — прежняя константа: короткие
        // вердикты `false`/`true` не раздувают резерв.
        let flat = SignalContract {
            key: "validator_flat".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": { "e1": { "type": "boolean" } },
                "required": ["e1"]
            }),
        };
        assert_eq!(
            contract_envelope_tokens(&flat.value_schema),
            crate::infra::ENVELOPE_TOKENS,
            "булев слотовый контракт не должен раздувать резерв"
        );
        // Неслотовый контракт — константа (поведение без изменений).
        let enum_schema = serde_json::json!({ "type": "string", "enum": ["А", "Б"] });
        assert_eq!(contract_envelope_tokens(&enum_schema), crate::infra::ENVELOPE_TOKENS);
    }

    /// 19.12.2026 (ТЗ спеца, шаг 1, Вариант А): bounded-контракт поднимает
    /// эффективный max_gen агента до `резерв конверта + reasoning_budget`:
    /// для валидатора 1221 + 1500 = 2721 → потолок общего дум-блока 3000 симв.
    /// (полные 1500 ток. думы), звенья bounded_repeat ≤ 2000 (движок не снимет
    /// потолок). Глобальный max_gen=2048 для остальных агентов не меняется.
    #[test]
    fn validator_bounded_contract_gets_full_think_budget() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        assert!(has_slot_verdict_plan(&c.value_schema), "валидатор — bounded-контракт");
        let reserve = contract_envelope_tokens(&c.value_schema);
        let effective_max_gen = 2048usize.max(reserve + 1500);
        let budget = crate::infra::auto_think_budget_chars_with_envelope(
            effective_max_gen,
            1500,
            think_slot_count(&c.value_schema),
            reserve,
        )
        .expect("валидатор имеет потолок общего блока");
        assert_eq!(
            budget, 3000,
            "при Варианте А валидатор получает полные 1500 ток. думы (3000 симв.)"
        );
        let grammar = build_signal_envelope_grammar_with_think_budget(&c, Some(budget));
        let draft = grammar
            .lines()
            .find(|l| l.starts_with("draft ::="))
            .unwrap_or_else(|| panic!("правило общего дум-блока потеряно, grammar:\n{}", grammar));
        assert_eq!(
            think_span_of(draft),
            (slot_min_chars(Some(budget)), budget),
            "сумма звеньев потолка обязана равняться [минимум, {budget}]: {draft}"
        );
        let unbounds = crate::infra::repetitions_engine_unbounds(&grammar);
        assert!(
            unbounds.is_empty(),
            "потолок 3000 обязан разбиться на звенья ≤ 2000: {unbounds:?}"
        );
        // Неслотовый контракт (ядро) признаком bounded НЕ является — шаг 1 его
        // бюджет не поднимает (его резерв закрыт шагом 2).
        let h = load_signal_contract(dir, "backend/core_hypothesizer").expect("контракт ядра");
        assert!(!has_slot_verdict_plan(&h.value_schema));
    }

    /// 19.12.2026 (ТЗ спеца, шаг 2): резерв конверта неслотового object-контракта
    /// считается по required-полям схемы, а не плоской константой 256.
    /// `core_hypothesizer` (схема из 9 полей): 2024 симв. → 1012 ток. (>256);
    /// дума при 2048 остаётся 2072 симв., звенья ≤ лимита движка.
    #[test]
    fn object_contract_envelope_is_honest_for_core_hypothesizer() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/core_hypothesizer").expect("контракт ядра");
        let reserve = contract_envelope_tokens(&c.value_schema);
        assert!(
            reserve > crate::infra::ENVELOPE_TOKENS,
            "честный резерв ядра больше константы 256: {reserve}"
        );
        assert!(
            (950..=1100).contains(&reserve),
            "резерв ядра в ожидаемом диапазоне ~1012 ток.: {reserve}"
        );
        let budget = crate::infra::auto_think_budget_chars_with_envelope(
            2048,
            1500,
            think_slot_count(&c.value_schema),
            reserve,
        )
        .expect("ядро имеет потолок думы");
        assert!(budget > 0, "дума ядра остаётся ненулевой: {budget}");
        let grammar = build_signal_envelope_grammar_with_think_budget(&c, Some(budget));
        let unbounds = crate::infra::repetitions_engine_unbounds(&grammar);
        assert!(
            unbounds.is_empty(),
            "движок молча снимет потолок у звеньев {unbounds:?}"
        );
    }

    /// Вердикт-union (05.11.2026): непустая строка или `false` проходит;
    /// число/null/пустая строка — честная ошибка эмиттеру (порча формы),
    /// а не тихий мусор downstream.
    #[test]
    fn validate_signal_value_rejects_malformed_verdict_union() {
        let c = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "e1": { "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 200 }, { "const": false }] }
                },
                "required": ["e1"]
            }),
        };
        assert!(validate_signal_value(&c, &serde_json::json!({ "e1": "Спазм лба: зажим" })).is_ok());
        assert!(validate_signal_value(&c, &serde_json::json!({ "e1": false })).is_ok());
        assert!(validate_signal_value(&c, &serde_json::json!({ "e1": 42 })).is_err());
        assert!(validate_signal_value(&c, &serde_json::json!({ "e1": "" })).is_err());
        assert!(validate_signal_value(&c, &serde_json::json!({ "e1": null })).is_err());
    }

    /// Нормализация вердикт-union (06.11.2026, инцидент маршрутизации:
    /// «false (…)»-строки дали surface_proven=true на пустых данных и повели
    /// пайплайн на shadow_worker): склеенная форма отказа канонизируется в
    /// `false` на границе сохранения сигнала; легитимные вердикты, не-union
    /// поля и не-объекты проходят без изменений.
    #[test]
    fn normalize_signal_value_canonizes_false_text_form() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "e1": { "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 200 }, { "const": false }] },
                "target": { "type": "string" }
            },
            "required": ["e1", "target"]
        });
        // Склеенная форма отказа (с лид-пробелами и хвостом) → false.
        let out = normalize_signal_value(
            &schema,
            &serde_json::json!({
                "e1": "  false (физическая боль без описания ментального тупика).\n\n",
                "target": "Спазм"
            }),
        );
        assert_eq!(out["e1"], serde_json::json!(false));
        // Легитимный вердикт-текст проходит без изменений.
        let out = normalize_signal_value(
            &schema,
            &serde_json::json!({ "e1": "  пользователь называл себя обязанным всем помогать" }),
        );
        assert_eq!(
            out["e1"],
            serde_json::json!("  пользователь называл себя обязанным всем помогать")
        );
        // «falsehood …» — латинское слово, не форма отказа.
        let out = normalize_signal_value(&schema, &serde_json::json!({ "e1": "falsehood фильма" }));
        assert_eq!(out["e1"], serde_json::json!("falsehood фильма"));
        // Не-union поле (target) не нормализуется, даже начинаясь с «false».
        let out = normalize_signal_value(
            &schema,
            &serde_json::json!({ "e1": "верлибр", "target": "false (…)" }),
        );
        assert_eq!(out["target"], serde_json::json!("false (…)"));
        // Литерал false не трогается; не-объект проходит насквозь.
        let out = normalize_signal_value(
            &schema,
            &serde_json::json!({ "e1": false, "target": "t" }),
        );
        assert_eq!(out["e1"], serde_json::json!(false));
        assert_eq!(
            normalize_signal_value(&schema, &serde_json::json!("скаляр")),
            serde_json::json!("скаляр")
        );
    }

    /// Грамматика боевого контракта валидатора (план спеца 13.11.2026,
    /// вектор убран 18.12.2026; один общий think-блок — 19.12.2026): ОДИН
    /// общий think-блок, затем 9 слотов-ПАР e1..e9 — канал решения ЛИТЕРАЛ
    /// bool (`"eN": bool`) + текст `"eN_text": pair-text-N` (строка с потолком
    /// maxLength схемы, пустая при false) + финальный `Target: ` (свободная
    /// строка, целевой якорь разбора); конверта с булями нет (Вариант B).
    /// Слот `Pattern vector` валидатору больше не принадлежит: единственный
    /// владелец вектора — core_hypothesizer.
    #[test]
    fn validator_contract_builds_pair_slot_grammar() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        let grammar = build_signal_envelope_grammar(&c);

        // Слоты-пары: bool-канал решения + текст с потолком схемы.
        for i in 1..=9 {
            assert!(
                grammar.contains(&format!(r#"slot-{i} ::= "Element {i}: ""#)),
                "слот {} потерян, grammar:\n{}",
                i,
                grammar
            );
            assert!(
                grammar.contains(&format!(
                    r#""\"e{i}\": " bool sp "\"e{i}_text\": " pair-text-{i}"#
                )),
                "пара e{i}/e{i}_text потеряна, grammar:\n{}",
                grammar
            );
            assert!(
                grammar.contains(&format!(r#"pair-text-{i} ::= "\"" string-char{{0,200}} "\"""#)),
                "потолок/пустота текста пары e{i} (maxLength схемы, minLength 0) потеряны, grammar:\n{}",
                grammar
            );
            assert!(
                !grammar.contains(&format!("verdict-value-{i}")),
                "боевой контракт e{i} — ПАРА bool+текст, union-вердикт не должен выпускаться, grammar:\n{}",
                grammar
            );
        }
        // Вектор — не поле валидатора: ни слота, ни enum-литералов.
        assert!(
            !grammar.contains("Pattern vector") && !grammar.contains("pattern_vector"),
            "валидатор не выбирает вектор (владелец — core_hypothesizer), grammar:\n{}",
            grammar
        );
        // Финальный слот — Target: свободная строка, без дум-тела.
        assert!(
            grammar.contains(r#"trail-0 ::= "Target: " "\"target\": " trail-0-value"#),
            "финальный слот Target потерян, grammar:\n{}",
            grammar
        );
        // Значение target защищено схемой (ТЗ спеца, Задача 1): minLength 1 /
        // maxLength 160 → string-char{1, 160}, а не свободный json-string.
        assert!(
            grammar.contains(r#"trail-0-value ::= "\"" string-char{1, 160} "\"""#),
            "правило значения target (схема min1/max160) потеряно, grammar:\n{}",
            grammar
        );
        // У Target дум-тела нет (свободная строка — вердикт-текст, не выбор).
        let target_line = grammar
            .lines()
            .find(|line| line.starts_with("trail-0 ::="))
            .unwrap_or_default();
        assert!(
            !target_line.contains("<think>"),
            "Target обязан остаться без дум-тела: {}",
            target_line
        );
        assert!(
            !grammar.contains("trail-1 ::="),
            "после Target финальных слотов нет (вектор убран), grammar:\n{}",
            grammar
        );
        // Класс string-char — канонический блок плагина (raw «<» запрещён).
        assert!(
            grammar.contains("string-char ::= [^\"\\\\<] | escape"),
            "текст пары обязан держать класс канонических строковых правил, grammar:\n{}",
            grammar
        );
        // Конверта нет (Вариант B); ровно один think-блок — общий, перед слотами.
        assert!(!grammar.contains("envelope-json"), "Вариант B не должен выпускать конверт, grammar:\n{}", grammar);
        assert!(
            grammar.contains("drafts-block ::= draft sp slot-1 sp slot-2 sp slot-3 sp slot-4 sp slot-5 sp slot-6 sp slot-7 sp slot-8 sp slot-9 sp trail-0"),
            "порядок: общий дум-блок → 9 слотов → Target, grammar:\n{}",
            grammar
        );
        assert!(
            grammar.lines().any(|l| l.starts_with("draft ::= \"<think>\"")),
            "общий think-блок потерян, grammar:\n{}",
            grammar
        );

        // Числа слотов: 19 required-полей (9 пар × 2 + target) — 10 слотов
        // вердикта; дум-блок ОДИН общий (19.12.2026), на него уходит весь
        // потолок думы.
        assert_eq!(draft_count_for_contract(&c.value_schema), 19);
        assert_eq!(think_slot_count(&c.value_schema), 1);
        assert_eq!(slot_anchor_labels(&c.value_schema, 19).map(|l| l.len()), Some(9));
        assert_eq!(verdict_slots_count_of(&grammar), 10, "9 слотов-пар + Target, grammar:\n{}", grammar);
        assert_eq!(grammar.matches("<think>").count(), 1, "ровно один think-блок, grammar:\n{}", grammar);
    }

    /// 19.12.2026 (ТЗ спеца, R5): у боевого валидатора ОДИН общий ограниченный
    /// think-блок, затем 9 пар вердиктов и `Target` — без 9 мини-draft по 350.
    /// Потолок общего блока — авто-расчёт при одном дум-блоке от бюджетов
    /// движка; звенья потолка ≤ лимита повтора движка (иначе движок молча
    /// снимает потолок). Цифра потолка печатается в сообщении проверки: по ней
    /// сверяется живой гейт «0 обрывов посреди слова».
    #[test]
    fn validator_common_think_block_auto_budget() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");
        assert_eq!(think_slot_count(&c.value_schema), 1, "у слотового контракта один общий дум-блок");

        // Боевые параметры движка: max_gen=2048, reasoning_budget=1500.
        let reserve = contract_envelope_tokens(&c.value_schema);
        let budget = crate::infra::auto_think_budget_chars_with_envelope(
            2048,
            1500,
            think_slot_count(&c.value_schema),
            reserve,
        )
        .expect("валидатор имеет потолок общего блока");
        println!(
            "валидатор: резерв конверта = {reserve} ток., потолок общего дум-блока = {budget} симв. \
             (минимум содержания {} симв.)",
            slot_min_chars(Some(budget))
        );
        // Потолок общий на весь разбор: он меньше СУММЫ прежних 9 слотов по
        // 350 симв. (резерв конверта с вердикт-текстами вычитается из бюджета
        // генерации целиком).
        assert!(
            budget < 9 * 350,
            "общий блок ({budget} симв., резерв конверта {reserve} ток.) обязан быть меньше \
             суммы прежних слотов ({} симв.)",
            9 * 350
        );

        let grammar = build_signal_envelope_grammar_with_think_budget(&c, Some(budget));
        let draft = grammar
            .lines()
            .find(|l| l.starts_with("draft ::="))
            .unwrap_or_else(|| panic!("правило общего дум-блока потеряно, grammar:\n{}", grammar));
        // Сумма звеньев = [минимум содержания, бюджет]: потолок в форме, разбиение
        // на звенья ничего не теряет.
        assert_eq!(
            think_span_of(draft),
            (slot_min_chars(Some(budget)), budget),
            "сумма звеньев потолка обязана равняться [минимум, {budget}]: {draft}"
        );
        assert!(draft.ends_with("\"</think>\""), "закрывающий think-литерал потерян: {draft}");
        // Движок молча развязывает звенья с верхом > лимита — таковых быть не должно.
        let unbounds = crate::infra::repetitions_engine_unbounds(&grammar);
        assert!(
            unbounds.is_empty(),
            "движок молча снимет потолок у звеньев {unbounds:?}: {grammar}"
        );
        // Ровно один think-блок на всю грамматику; за ним — слоты без дум-тела.
        assert_eq!(grammar.matches("<think>").count(), 1, "дум-блок обязан быть один: {grammar}");
        for i in 1..=9 {
            let slot = grammar
                .lines()
                .find(|l| l.starts_with(&format!("slot-{i} ::=")))
                .unwrap_or_else(|| panic!("слот {i} потерян, grammar:\n{grammar}"));
            assert!(
                !slot.contains("<think>"),
                "у слота {i} не должно быть собственного дум-тела: {slot}"
            );
        }
        // Сборка значения из ответа нового формата (общий блок + слоты).
        let mut answer = String::from(
            "<think>разбор всех элементов подряд; цитата формата: \"e9\": true — не итог</think>\n",
        );
        let mut expected = serde_json::Map::new();
        for i in 1..=9 {
            let (verdict, text) = if i % 2 == 0 {
                (false, "")
            } else {
                (true, "сказал сам")
            };
            answer.push_str(&format!(
                "Element {i}: \"e{i}\": {verdict}, \"e{i}_text\": \"{text}\"\n"
            ));
            expected.insert(format!("e{i}"), Value::Bool(verdict));
            expected.insert(format!("e{i}_text"), Value::String(text.to_string()));
        }
        answer.push_str("Target: \"target\": \"тупик на входе\"");
        expected.insert("target".to_string(), Value::String("тупик на входе".to_string()));
        assert_eq!(
            assemble_slot_signal_value(&c.value_schema, &answer),
            Some(Value::Object(expected)),
            "ответ формата «общий think-блок + слоты» обязан собираться"
        );
    }

    /// Защита от продолжения идентификатора: `trueish`/`true_x`/`falsehood` —
    /// не булевы литералы и вердиктом служить не могут.
    #[test]
    fn find_bool_after_key_rejects_identifiers() {
        assert_eq!(find_bool_after_key("\"e1\": trueish", "e1"), None);
        assert_eq!(find_bool_after_key("\"e1\": true_x", "e1"), None);
        assert_eq!(find_bool_after_key("\"e1\": falsehood", "e1"), None);
        assert_eq!(find_bool_after_key("\"e1\": true", "e1"), Some(true));
        assert_eq!(find_bool_after_key("\"e1\": false", "e1"), Some(false));
    }

    // ═══════════════════════════════════════════════════════════════════
    // ТЕСТЫ ГИПОТЕЗ: формат GBNF для <think> тегов
    // ═══════════════════════════════════════════════════════════════════

    /// Гипотеза 1: Токенный синтаксис <thingk> / <end_of_think> (канонический из GBNF README llama.cpp)
    /// Проверяет что грамматика содержит токенные ссылки, а НЕ строковые литералы.
    #[test]
    fn hypothesis_token_syntax_no_string_literals() {
        let c = SignalContract {
            key: "test_key".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "field_a": { "type": "boolean" }
                },
                "required": ["field_a"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);
        // Гибридный черновик (Method 3 из docs/gbnf.md): <think> ... </think>
        assert!(grammar.contains("<think>"), "должен быть <think>, grammar:\n{}", grammar);
        assert!(grammar.contains("</think>"), "должен быть </think>, grammar:\n{}", grammar);
        assert!(grammar.contains("drafts-block"), "должно быть правило drafts-block, grammar:\n{}", grammar);
        // Не должно быть токенного синтаксиса (не работает с gemma-4)
        assert!(!grammar.contains("<thingk>"), "не должно быть токена <thingk>");
        assert!(!grammar.contains("<end_of_think>"), "не должно быть токена <end_of_think>");
    }

    /// think-блок (Method 3) как в docs/gbnf.md — проверяем его присутствие
    #[test]
    fn hypothesis_string_literal_without_newline() {
        let c = SignalContract {
            key: "test_key".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "field_a": { "type": "boolean" }
                },
                "required": ["field_a"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);
        // Должен быть think-блок как в docs/gbnf.md (Method 3)
        assert!(grammar.contains("<think>") && grammar.contains("</think>"), "должен быть think-блок, grammar:\n{}", grammar);
        // Корень правила должен начинаться с root ::=
        let root_line = grammar.lines().next().unwrap_or("");
        assert!(root_line.starts_with("root ::="), "корень должен быть root ::=");
    }

    /// Гипотеза 3 (обновлена 01.11.2026, Вариант B): для e-контрактов «полной
    /// формой» стали слоты с вердиктами — конверт (tool/arguments/key) устранён,
    /// значение собирается кодом из слотов. Конверт остаётся только у не-e
    /// контрактов (enum/pattern/object-строки).
    #[test]
    fn hypothesis_full_envelope_structure() {
        let e_contract = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "e1": { "type": "boolean" }
                },
                "required": ["e1"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&e_contract);

        // Слотовая форма: общий think → вердикт-токен за меткой слота; правила
        // root/drafts-block/sp/bool.
        assert!(grammar.contains("drafts-block"), "должно быть правило drafts-block");
        assert!(grammar.contains(r#"slot-1 ::= "Element 1: ""#), "должен быть якорь слота 1");
        assert!(grammar.contains(r#""\"e1\": " bool"#), "должен быть вердикт-токен e1");
        assert!(
            grammar.lines().any(|l| l.trim_start().starts_with("bool ::=")),
            "должно быть определение bool"
        );
        // Конверта у e-контракта больше нет — канал «угадать всё в конце» закрыт.
        assert!(
            !grammar.contains("envelope-json") && !grammar.contains("emit_signal"),
            "у e-контракта конверт устранён: {}",
            grammar
        );

        // Не-e контракт (enum) по-прежнему идёт через полный конверт.
        let enum_contract = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({
                "type": "string",
                "enum": ["НУЖНА РУКОСТЬ", "РУКОСТЬ ИЗВЕСТНА"]
            }),
        };
        let enum_grammar = build_signal_envelope_grammar(&enum_contract);
        assert!(
            enum_grammar.contains("envelope-json") && enum_grammar.contains("emit_signal"),
            "у не-e контракта конверт обязан остаться: {}",
            enum_grammar
        );
    }

    /// Гипотеза 4: Enum-контракт — должен содержать альтернативы строк
    #[test]
    fn hypothesis_enum_contract_variants() {
        let c = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({
                "type": "string",
                "enum": ["НУЖНА РУКОСТЬ", "РУКОСТЬ ИЗВЕСТНА"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);

        // Enum-контракт должен содержать альтернативы
        assert!(grammar.contains("НУЖНА РУКОСТЬ"), "должен быть вариант НУЖНА РУКОСТЬ");
        assert!(grammar.contains("РУКОСТЬ ИЗВЕСТНА"), "должен быть вариант РУКОСТЬ ИЗВЕСТНА");
        // Не должно быть пустого bool_members
        assert!(!grammar.contains("bool_members ::="), "не должно быть пустого bool_members");
    }

    /// Гипотеза 5: Pattern-контрат стринг — должен содержать цифры 1-9
    #[test]
    fn hypothesis_pattern_contract_digits() {
        let c = SignalContract {
            key: "destructor_type".to_string(),
            value_schema: serde_json::json!({
                "type": "string",
                "pattern": "^[1-9]$"
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);
        // Pattern ^[1-9]$ должен содержать цифры
        for d in 1..=9 {
            let needle = format!("\"\\\"{}\\\"\"", d);
            assert!(grammar.contains(&needle), "должна быть цифра {} (ищи {}), grammar:\n{}", d, needle, grammar);
        }
    }

    /// Гипотеза 6: destructor_detector — object с 5 строковыми ключами
    #[test]
    fn hypothesis_destructor_detector_object() {
        let c = SignalContract {
            key: "diagnostic_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "idol": { "type": "string" },
                    "threat": { "type": "string" },
                    "destructor": { "type": "string" },
                    "pleasure_ban": { "type": "string" },
                    "paradoxical_loop": { "type": "string" }
                },
                "required": ["idol", "threat", "destructor", "pleasure_ban", "paradoxical_loop"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);

        // Должны быть все ключи
        for key in &["idol", "threat", "destructor", "pleasure_ban", "paradoxical_loop"] {
            assert!(grammar.contains(key), "грамматика должна содержать {}", key);
        }
        // Не должно быть пустых правил
        assert!(!grammar.contains("bool_members ::="), "не должно быть пустого bool_members");
    }

    /// 19.12.2026: потолок 3000 эмитился как `think-char{375} think-char{0,2625}`;
    /// движок (llama.cpp b13372, MAX_REPETITION_THRESHOLD = 2000) молча
    /// превращает `{0,2625}` в `{0,}` — 3 из 3 вызовов core_hypothesizer
    /// выгорели в думателе до MAX_TOKENS (5168–6457 симв, слепой Phase 2).
    /// Потолок обязан уходить звеньями ≤ 2000 — иначе его не существует.
    #[test]
    fn think_ceiling_survives_the_engine_repetition_cap() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/core_hypothesizer")
            .expect("контракт core_hypothesizer");
        // Боевые параметры (max_gen=2048, reasoning_budget=1500, 1 дум-блок);
        // резерв конверта — честный по схеме (ТЗ спеца 19.12.2026, шаг 2):
        // 1012 ток. вместо прежней константы 256, поэтому думе остаётся
        // 1036 ток. (2072 симв.) — см. `object_contract_envelope_is_honest_for_core_hypothesizer`.
        let reserve = contract_envelope_tokens(&c.value_schema);
        let budget = crate::infra::auto_think_budget_chars_with_envelope(
            2048,
            1500,
            think_slot_count(&c.value_schema),
            reserve,
        )
        .expect("неслотовый контракт имеет потолок");
        assert_eq!(budget, 2072, "боевой бюджет core_hypothesizer при честном резерве {reserve} ток.");

        let grammar = build_signal_envelope_grammar_with_think_budget(&c, Some(budget));
        let draft = grammar
            .lines()
            .find(|l| l.starts_with("draft ::="))
            .unwrap_or_else(|| panic!("правило draft потеряно, grammar:\n{}", grammar));
        // Сумма звеньев = [минимум содержания, бюджет]: разбиение ничего не теряет.
        let (mut lo, mut hi) = (0usize, 0usize);
        let mut rest = draft;
        while let Some(p) = rest.find("think-char{") {
            let inner = &rest[p + "think-char{".len()..];
            let close = inner.find('}').expect("закрывающая скобка квантификатора");
            let (l, h) = match inner[..close].split_once(',') {
                Some((l, h)) => (l.parse::<usize>().unwrap(), h.parse::<usize>().unwrap()),
                None => {
                    let n = inner[..close].parse::<usize>().unwrap();
                    (n, n)
                }
            };
            lo += l;
            hi += h;
            rest = &inner[close + 1..];
        }
        assert_eq!(
            (lo, hi),
            (slot_min_chars(Some(budget)), budget),
            "сумма звеньев потолка обязана равняться бюджету: {draft}"
        );
        let unbounds = crate::infra::repetitions_engine_unbounds(&grammar);
        assert!(
            unbounds.is_empty(),
            "движок молча снимет потолок у звеньев {unbounds:?}: {grammar}"
        );
        assert!(draft.ends_with("\"</think>\""), "закрывающий think-литерал потерян: {draft}");
    }

    /// Реальный core_hypothesizer: грамматика по схеме (ТЗ спеца, Задачи 1/3/5).
    /// Неслотовый контракт → один дум-слот; `next_step` и `vector_1_id` —
    /// только литералы enum (без свободного json-string), в порядке required;
    /// длины полей string-char по схеме; ни одно имя GBNF-правила не содержит `_`.
    #[test]
    fn core_hypothesizer_grammar_is_schema_bounded() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/core_hypothesizer").expect("контракт core_hypothesizer");
        let grammar = build_signal_envelope_grammar(&c);

        // Задача 3: ровно один черновик, не пять.
        assert!(
            grammar.contains("drafts-block ::= draft{1}"),
            "неслотовый контракт обязан давать draft{{1}}, grammar:\n{}",
            grammar
        );
        assert_eq!(think_slot_count(&c.value_schema), 1, "think_slot_count неслотового контракта");

        // Все 9 литералов vector_1_id из схемы присутствуют.
        let expected_literals = [
            "Core 5 | Protection 7 | Symptom 1",
            "Core 1 | Protection 4 | Symptom 2",
            "Core 9 | Protection 6 | Symptom 3",
            "Core 7 | Protection 1 | Symptom 4",
            "Core 2 | Protection 8 | Symptom 5",
            "Core 3 | Protection 9 | Symptom 6",
            "Core 8 | Protection 5 | Symptom 7",
            "Core 4 | Protection 2 | Symptom 8",
            "Core 6 | Protection 3 | Symptom 9",
        ];
        for literal in expected_literals {
            assert!(
                grammar.contains(&format!(r#""\"{literal}\"""#)),
                "литерал vector_1_id «{literal}» отсутствует, grammar:\n{}",
                grammar
            );
        }
        // field-0 — next_step (развилка режима): только литералы, не json-string.
        let field0_line = grammar
            .lines()
            .find(|line| line.starts_with("field-0-value ::="))
            .unwrap_or_else(|| panic!("правило field-0-value потеряно, grammar:\n{}", grammar));
        assert!(
            !field0_line.contains("json-string"),
            "в правиле поля next_step не должно быть свободного json-string: {}",
            field0_line
        );
        assert!(
            field0_line.contains(r#""\"immerse\"""#) && field0_line.contains(r#""\"deepen\"""#),
            "field-0-value обязан нести литералы immerse/deepen: {}",
            field0_line
        );
        // field-1 — vector_1_id: enum каталога, не свободная строка.
        let field1_line = grammar
            .lines()
            .find(|line| line.starts_with("field-1-value ::="))
            .unwrap_or_else(|| panic!("правило field-1-value потеряно, grammar:\n{}", grammar));
        assert!(
            !field1_line.contains("json-string"),
            "в правиле поля vector_1_id не должно быть свободного json-string: {}",
            field1_line
        );
        assert!(
            field1_line.contains(r#""\"Core 5 | Protection 7 | Symptom 1\"""#),
            "field-1-value обязан нести enum-литералы: {}",
            field1_line
        );

        // Порядок полей в value-field: next_step первым, vector_1_id вторым (required).
        let value_field_line = grammar
            .lines()
            .find(|line| line.starts_with("value-field ::="))
            .unwrap_or_else(|| panic!("value-field потерян, grammar:\n{}", grammar));
        let first_key_start = value_field_line
            .find("next_step")
            .expect("next_step в value-field");
        let others_min = ["vector_1_id", "vector_decision", "chosen_or_latest_clue", "deepen_target_e3"]
            .iter()
            .filter_map(|k| value_field_line.find(k))
            .min()
            .unwrap_or(usize::MAX);
        assert!(
            first_key_start < others_min,
            "next_step обязан идти первым в value-field (порядок required): {}",
            value_field_line
        );

        // field-2 — vector_decision: enum причины смены вектора, не строка.
        let field2_line = grammar
            .lines()
            .find(|line| line.starts_with("field-2-value ::="))
            .unwrap_or_else(|| panic!("правило field-2-value потеряно, grammar:\n{}", grammar));
        assert!(
            !field2_line.contains("json-string")
                && field2_line.contains(r#""\"initial\"""#)
                && field2_line.contains(r#""\"switch_contradiction\"""#),
            "field-2-value обязан нести enum vector_decision: {}",
            field2_line
        );

        // Длины строковых полей по схеме (индексы по порядку required;
        // `vector_2_id` из контракта убран 19.12.2026 — сдвиг на один назад):
        // 3=chosen min0/max300, 4=escape min0/max300,
        // 5=deepen_target_e3 min0/max350, 6=tried_angles min0/max300.
        for (idx, label) in [
            (3, "chosen_or_latest_clue"),
            (4, "escape_to_close"),
            (6, "tried_angles"),
        ] {
            assert!(
                grammar.contains(&format!(
                    r#"field-{idx}-value ::= "\"" string-char{{0, 300}} "\"""#
                )),
                "{label}: string-char{{0,300}} потерян, grammar:\n{}",
                grammar
            );
        }
        assert!(
            grammar.contains(r#"field-5-value ::= "\"" string-char{0, 350} "\"""#),
            "deepen_target_e3: string-char{{0,350}} потерян, grammar:\n{}",
            grammar
        );

        // Ни одно имя GBNF-правила (LHS до ::=) не содержит `_`.
        for line in grammar.lines() {
            if let Some(lhs) = line.split("::=").next() {
                assert!(
                    !lhs.contains('_'),
                    "имя GBNF-правила не должно содержать '_': {}",
                    line
                );
            }
        }
    }

    /// Реальный core_hypothesizer: валидатор по схеме (ТЗ спеца, Задачи 2/5).
    /// Мусорные формы vector_1_id отклоняются, точный литерал принимается;
    /// minLength по пробелам; maxLength по chars() кириллицы (300/350 — границы).
    #[test]
    fn core_hypothesizer_validator_rejects_garbage_enum_and_lengths() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/core_hypothesizer").expect("контракт core_hypothesizer");

        let valid = serde_json::json!({
            "next_step": "immerse",
            "vector_1_id": "Core 6 | Protection 3 | Symptom 9",
            "vector_decision": "initial",
            "chosen_or_latest_clue": "",
            "escape_to_close": "",
            "deepen_target_e3": "",
            "tried_angles": ""
        });
        assert_eq!(validate_signal_value(&c, &valid), Ok(()), "валидный литерал enum обязан проходить");

        for bad in [
            "ВЕКТОР 9 — Core 6 | Protection 3 | Symptom 9",
            "ВЕКТОР 9",
            "ВЕКТОР 3 — `Core 9 | Protection 6 | Symptom 3`",
        ] {
            let mut v = valid.clone();
            v["vector_1_id"] = serde_json::Value::String(bad.to_string());
            assert!(
                validate_signal_value(&c, &v).is_err(),
                "мусорный vector_1_id «{bad}» обязан отклоняться"
            );
        }

        // next_step — только immerse/deepen: свободная строка отклоняется.
        let mut v = valid.clone();
        v["next_step"] = serde_json::json!("копать глубже");
        assert!(validate_signal_value(&c, &v).is_err(), "не-enum next_step обязан отклоняться");

        // vector_decision — только enum: свободная строка отклоняется.
        let mut v = valid.clone();
        v["vector_decision"] = serde_json::json!("поменял мнение");
        assert!(validate_signal_value(&c, &v).is_err(), "не-enum vector_decision обязан отклоняться");

        // maxLength по СИМВОЛАМ: ровно 300 кириллических — Ok, 301 — Err.
        let exact = "ж".repeat(300);
        let over = "ж".repeat(301);
        let mut v = valid.clone();
        v["chosen_or_latest_clue"] = serde_json::Value::String(exact);
        assert_eq!(validate_signal_value(&c, &v), Ok(()), "300 кириллических символов обязаны проходить");
        let mut v = valid.clone();
        v["chosen_or_latest_clue"] = serde_json::Value::String(over);
        assert!(validate_signal_value(&c, &v).is_err(), "301 кириллический символ обязан отклоняться");

        // deepen_target_e3 — свой потолок 350.
        let mut v = valid.clone();
        v["deepen_target_e3"] = serde_json::Value::String("ж".repeat(350));
        assert_eq!(validate_signal_value(&c, &v), Ok(()), "350 символов deepen_target_e3 обязаны проходить");
        let mut v = valid.clone();
        v["deepen_target_e3"] = serde_json::Value::String("ж".repeat(351));
        assert!(validate_signal_value(&c, &v).is_err(), "351 символ deepen_target_e3 обязан отклоняться");

        // Лишние ключи при additionalProperties:false — отклоняются.
        let mut v = valid.clone();
        v["extra_field"] = serde_json::json!("x");
        assert!(validate_signal_value(&c, &v).is_err(), "лишний ключ обязан отклоняться");
    }

    /// Реальный validator: валидатор по схеме (ТЗ спеца, Задачи 2/5).
    /// Пустой target и 161-символьный кириллический target отклоняются;
    /// 160 проходит. `pattern_vector` валидатору больше не принадлежит
    /// (18.12.2026): вектор выбирает core_hypothesizer, лишний ключ при
    /// additionalProperties:false обязан отклоняться.
    #[test]
    fn validator_validator_rejects_bad_trailing_values() {
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let c = load_signal_contract(dir, "backend/validator").expect("контракт валидатора");

        let mut valid_obj = serde_json::Map::new();
        for i in 1..=9 {
            valid_obj.insert(format!("e{i}"), serde_json::Value::Bool(false));
            valid_obj.insert(format!("e{i}_text"), serde_json::Value::String(String::new()));
        }
        valid_obj.insert("target".to_string(), serde_json::json!("мишень"));
        let valid = serde_json::Value::Object(valid_obj);
        assert_eq!(validate_signal_value(&c, &valid), Ok(()), "валидный validator обязан проходить");

        let mut bad = valid.clone();
        bad["pattern_vector"] = serde_json::json!("none");
        assert!(
            validate_signal_value(&c, &bad).is_err(),
            "pattern_vector — не поле валидатора: лишний ключ обязан отклоняться"
        );

        let mut bad = valid.clone();
        bad["target"] = serde_json::json!("");
        assert!(validate_signal_value(&c, &bad).is_err(), "пустой target обязан отклоняться");

        let mut exact = valid.clone();
        exact["target"] = serde_json::Value::String("ж".repeat(160));
        assert_eq!(validate_signal_value(&c, &exact), Ok(()), "160 кириллических символов target обязаны проходить");
        let mut over = valid.clone();
        over["target"] = serde_json::Value::String("ж".repeat(161));
        assert!(validate_signal_value(&c, &over).is_err(), "161 кириллический символ target обязан отклоняться");
    }

    /// Top-level контракты: enum, pattern ^[1-9]$, Union без true и с лимитом
    /// (ТЗ спеца, Задача 5).
    #[test]
    fn top_level_contracts_validate_enum_pattern_union() {
        // enum (archive/focus_keeper).
        let path = schema_path();
        let dir = path.parent().expect("папка signals");
        let enum_c = load_signal_contract(dir, "archive/focus_keeper").expect("контракт focus_keeper");
        assert!(validate_signal_value(&enum_c, &serde_json::json!("Кластер")).is_ok());
        assert!(validate_signal_value(&enum_c, &serde_json::json!("НЕ ИЗ ENUM")).is_err());

        // pattern ^[1-9]$.
        let pattern_c = SignalContract {
            key: "digit".to_string(),
            value_schema: serde_json::json!({ "type": "string", "pattern": "^[1-9]$" }),
        };
        assert!(validate_signal_value(&pattern_c, &serde_json::json!("1")).is_ok());
        assert!(validate_signal_value(&pattern_c, &serde_json::json!("0")).is_err());
        assert!(validate_signal_value(&pattern_c, &serde_json::json!("")).is_err());

        // Union string|false: Bool(true) НЕ валиден (старая дыра Bool(_)),
        // строка сверх maxLength отклоняется.
        let union_c = SignalContract {
            key: "u".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "e1": { "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 5 }, { "const": false }] }
                },
                "required": ["e1"]
            }),
        };
        assert!(validate_signal_value(&union_c, &serde_json::json!({ "e1": false })).is_ok());
        assert!(validate_signal_value(&union_c, &serde_json::json!({ "e1": "текст" })).is_ok());
        assert!(validate_signal_value(&union_c, &serde_json::json!({ "e1": true })).is_err(), "Bool(true) в Union обязан отклоняться");
        assert!(validate_signal_value(&union_c, &serde_json::json!({ "e1": "шесть7" })).is_err(), "строка сверх maxLength Union обязана отклоняться");
    }

    /// Массивы и вложенные объекты в грамматике/описаниях (28.12.2026,
    /// psychotherapist_v2): до этой поддержки `type:"array"` падал в `_` →
    /// строка, и локальная модель была ОБЯЗАНА выдать строку вместо массива.
    #[test]
    fn array_contract_grammar_renders_items_bounded() {
        let c = SignalContract {
            key: "analyst_patch".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "claims": {
                        "type": "array",
                        "maxItems": 9,
                        "items": {
                            "type": "object",
                            "properties": {
                                "element": { "type": "string", "enum": ["e1", "e2"] },
                                "action": { "type": "string", "enum": ["confirm", "retract"] },
                                "quote": { "type": "string", "minLength": 1, "maxLength": 200 }
                            },
                            "required": ["element", "action", "quote"]
                        }
                    },
                    "move_type": { "type": "string", "enum": ["clarify_e6", "probe_element"] }
                },
                "required": ["claims", "move_type"]
            }),
        };
        let grammar = build_signal_envelope_grammar(&c);
        assert!(
            grammar.contains("::= \"[\" sp \"]\" | \"[\" sp "),
            "массив рендерится массивом (пустой | непустой), а не строкой:\n{grammar}"
        );
        assert!(
            grammar.contains("\"\\\"element\\\"\""),
            "элемент массива — вложенный объект с ключами:\n{grammar}"
        );
        assert!(
            grammar.contains("\"\\\"e1\\\"\" | \"\\\"e2\\\"\""),
            "enum элемента — литералы по схеме:\n{grammar}"
        );
        assert!(
            crate::infra::repetitions_engine_unbounds(&grammar).is_empty(),
            "звенья повторения не должны развязываться движком:\n{grammar}"
        );
        // Валидатор (SSOT) принимает образец и отклоняет строку вместо массива.
        assert!(validate_signal_value(
            &c,
            &serde_json::json!({
                "claims": [{ "element": "e1", "action": "confirm", "quote": "болит лоб" }],
                "move_type": "clarify_e6"
            })
        )
        .is_ok());
        assert!(validate_signal_value(
            &c,
            &serde_json::json!({ "claims": "не массив", "move_type": "clarify_e6" })
        )
        .is_err());
        // Описания items видны в обоих промпт-блоках (локальный и облачный).
        let local = build_local_signal_semantics_block(&c);
        assert!(
            local.contains("элемент — объект"),
            "локальный блок обязан описывать items:\n{local}"
        );
        let cloud = describe_value_schema(&c.value_schema);
        assert!(
            cloud.contains("элементы — объект"),
            "облачный блок обязан описывать items:\n{cloud}"
        );
    }

    /// Боевые контракты psychotherapist_v2 (claims/hypotheses_updates/results —
    /// массивы объектов, maxItems ≤9) строят валидную грамматику с
    /// ограниченными повторениями и проходят SSOT-валидацию образцов.
    #[test]
    fn psycho_v2_contracts_render_arrays_bounded() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agents/psychotherapist_v2/signals");
        let analyst = load_signal_contract(&dir, "backend/analyst").expect("контракт analyst v2");
        let verifier = load_signal_contract(&dir, "backend/verifier").expect("контракт verifier v2");
        for (c, sample) in [
            (
                &analyst,
                serde_json::json!({
                    "target_update": "",
                    "claims": [{ "element": "e6", "action": "confirm", "quote": "сын ушёл из дома" }],
                    "hypotheses_updates": [{
                        "vector_id": "Core 5 | Protection 7 | Symptom 1",
                        "status": "active",
                        "evidence_for": "тяжесть в груди",
                        "evidence_against": ""
                    }],
                    "add_angle": "",
                    "move_type": "clarify_e6",
                    "move_focus": ""
                }),
            ),
            (
                &verifier,
                serde_json::json!({
                    "e6_state": "life_event",
                    "results": [{
                        "element": "e6",
                        "action": "confirm",
                        "approved": true,
                        "clean_text": "сын ушёл из дома"
                    }]
                }),
            ),
        ] {
            let grammar = build_signal_envelope_grammar(c);
            assert!(
                crate::infra::repetitions_engine_unbounds(&grammar).is_empty(),
                "{}: движок развяжет потолки:\n{grammar}",
                c.key
            );
            assert!(
                grammar.contains("::= \"[\" sp \"]\" | \"[\" sp "),
                "{}: массив рендерится массивом:\n{grammar}",
                c.key
            );
            assert!(
                validate_signal_value(c, &sample).is_ok(),
                "{}: эталонный образец обязан проходить валидацию",
                c.key
            );
            // Строка вместо массива обязана отклоняться валидатором.
            let mut bad = sample.clone();
            let first_array_key = bad
                .as_object()
                .unwrap()
                .iter()
                .find(|(_, v)| v.is_array())
                .map(|(k, _)| k.clone())
                .expect("в схеме есть массив");
            bad[first_array_key.as_str()] = serde_json::json!("строка");
            assert!(
                validate_signal_value(c, &bad).is_err(),
                "{}: строка вместо массива обязана отклоняться",
                c.key
            );
        }
    }

}