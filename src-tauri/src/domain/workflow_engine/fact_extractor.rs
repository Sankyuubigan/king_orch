use std::fs;
use std::path::Path;

use crate::domain::workflow_engine::parser::{FactDef, FactsFile, OutputFieldDef, WorkflowConfig};

/// Строит промпт для fact-экстрактора.
/// Если `facts` пуст и указан `facts_file` — загружает факты из внешнего файла лениво.
pub fn build_extractor_prompt(
    config: &WorkflowConfig,
    user_message: &str,
    signals: &str,
    workflow_dir: Option<&Path>,
    history: &str,
    image_candidates: &str,
) -> String {
    let facts = resolve_facts(config, workflow_dir);
    let phases = resolve_phases(config, workflow_dir);
    let output_fields = resolve_output_fields(config, workflow_dir);
    let prompt = resolve_extractor_prompt(config, workflow_dir);

    if let Some(ref custom_prompt) = prompt {
        let facts_list = build_list(&facts);
        let phases_list = build_list(&phases);
        let result = custom_prompt
            .replace("{{ facts }}", &facts_list)
            .replace("{{ phases }}", &phases_list)
            .replace("{{ signals }}", signals)
            .replace("{{ user_message }}", user_message)
            .replace("{{ history }}", history)
            .replace("{{ image_candidates }}", image_candidates);
        return result;
    }

    build_default_prompt(
        &facts,
        &phases,
        &output_fields,
        user_message,
        signals,
        history,
    )
}

/// Ожидаемые ключи выхода экстрактора: id boolean-фактов + строковые поля + фаза.
/// Это контракт, из которого строятся и промпт, и грамматика, и валидация.
pub fn expected_output_keys(config: &WorkflowConfig, workflow_dir: Option<&Path>) -> Vec<String> {
    let facts = resolve_facts(config, workflow_dir);
    let output_fields = resolve_output_fields(config, workflow_dir);
    let phases = resolve_phases(config, workflow_dir);
    let mut keys: Vec<String> = facts.iter().map(|f| f.id.clone()).collect();
    keys.extend(output_fields.iter().map(|f| f.id.clone()));
    if !phases.is_empty() {
        keys.push("phase".to_string());
    }
    keys
}

/// Канонический блок трактовки критериев — SSOT для всех промптов, где модель
/// выносит вердикт по написанным критериям.
///
/// Раньше этот текст жил только здесь, а стенд System-2 (`verdict_contract`)
/// держал собственную копию правил — с асимметричным перекосом («только при
/// прямом подтверждении; иначе false», «если сомневаешься — false»). Из-за
/// копии замер System-2 мерил НЕ боевой промпт, а другой: на `neurosis_base`
/// модель выдала FN=110 из 234 полей (51.3%), потому что директива гасила всё
/// в `false`. Боевой блок никакого перекоса не содержит.
///
/// Блок нейтрален по направлению: он запрещает домысливать «общий смысл»,
/// но НЕ велит гасить неуверенность в `false`. Выбор между `true`/`false`
/// задаёт критерий факта, а не этот блок.
pub const CRITERIA_INTERPRETATION_BLOCK: &str = "\n\n### Жёсткое правило трактовки критериев\n\
     Строго следуй написанным критериям каждого факта. Не делай собственных выводов, \
     противоречащих критерию, — критерии могут прямо требовать противоположного тому, что \
     кажется «общим смыслом». Оценивай каждый факт независимо, по его собственному критерию.";

/// Гибридная GBNF-грамматика (Method 3) по контракту из facts.yaml.
/// think-block + строгий JSON с точными ключами. Модель может думать в
/// <think>...</think>, затем выдаёт JSON — блок think НЕ ограничен по длине.
/// Размышление при этом подавляется флагом `disable_reasoning = true` на
/// боевом вызове (`nodes.rs`, нода `llm_fact_extractor`), который уходит в
/// llama-server как `chat_template_kwargs: {"enable_thinking": false}`.
/// То есть think запрещён НЕ грамматикой, а подсказкой движка: если шаблон
/// модели эту подсказку проигнорирует, бюджет `n_predict` уйдёт в
/// размышление. Конструктивная защита (ограничение think в грамматике) в
/// бою НЕ применена — см. `tasks/08.10.26 …md` §2.5. Ограничение 300 символов
/// существовало 31.10.2026 один день и откатлено решением владельца:
/// перестраховка резала качество мышления на машинах, где бага нет.
/// Остаточные риски закрыты конструктивно: тишину SSE при живом сервере
/// чинит сторож живости stderr (плагин, `engine_last_progress_ms`), а случай
/// «бюджет сгорел в think, JSON не родился» — retry факт-экстрактора
/// (`nodes.rs`) и Phase-2 JSON-only fallback у сигналов (`orchestrator/mod.rs`).
/// Boolean-ключи факт-экстрактора: факты БЕЗ values (enum) — boolean (true/false).
/// Единый источник правды: используется и в грамматике, и в этапе парсинга
/// (nodes.rs), чтобы enum-факт (например `somatic_presence`) НЕ приводился
/// к boolean и не терял строковое значение.
pub fn bool_fact_ids(config: &WorkflowConfig, workflow_dir: Option<&Path>) -> Vec<String> {
    resolve_facts(config, workflow_dir)
        .iter()
        .filter(|f| f.values.is_empty())
        .map(|f| f.id.clone())
        .collect()
}

/// Гибридная грамматика факт-экстрактора через ЕДИНУЮ точку сборки
/// JSON-контрактов (SSOT в плагине, `get_json_contract_grammar`): think-блок
/// автоматически ограничен бюджетами движка — тот же авто-потолок, что у
/// signal-агентов и боевого валидатора (пробы через envelope-грамматику).
/// Ornith-класс, игнорирующий `enable_thinking=false`, больше не может сжечь
/// весь `n_predict` в незакрытом `<think>` (лог юзера 01.11.26: 2×400 с,
/// 0 видимых токенов, MAX_TOKENS). Потолок — МАКСИМУМ: короткая дума не
/// режется, качество мышления на здоровых машинах не страдает (откат G1
/// от 31.10.26 не нарушаем — здесь формула от бюджетов, а не фиксированные
/// 300 символов). Реактивная вторая линия — `build_facts_grammar_json_only`
/// (ретрай в `nodes.rs`).
pub fn build_facts_grammar(
    config: &WorkflowConfig,
    workflow_dir: Option<&Path>,
    max_gen_tokens: usize,
    reasoning_budget: usize,
) -> String {
    let (bool_keys, string_keys) = facts_json_keys(config, workflow_dir);
    let base = crate::infra::build_json_object_grammar_with_keys(&bool_keys, &string_keys);
    crate::infra::get_json_contract_grammar(&base, max_gen_tokens, reasoning_budget, 1)
}

/// JSON-only грамматика факт-экстрактора: тот же контракт ключей, но БЕЗ
/// think-блока. Реактивная вторая линия защиты (аналог Phase-2 JSON-only
/// fallback у signal-агентов, `orchestrator/mod.rs`): если первая попытка
/// с гибридной грамматикой не дала валидный JSON, повтор идёт с грамматикой,
/// в которой think структурно невозможен — первый токен обязан быть `{`.
/// Это закрывает отказ «шаблон модели проигнорировал enable_thinking=false,
/// весь n_predict сгорел в незакрытом <think>, JSON не родился» (лог юзера
/// 01.11.26: Ornith, 2×400с, 0 видимых токенов, MAX_TOKENS) — при повторе
/// канал отказа устранён, а не повторен. Первая попытка остаётся гибридной:
/// качество мышления на здоровых машинах не режется (откат G1 не нарушаем —
/// лимитов think здесь нет, есть запрет через полную невозможность).
pub fn build_facts_grammar_json_only(
    config: &WorkflowConfig,
    workflow_dir: Option<&Path>,
) -> String {
    let (bool_keys, string_keys) = facts_json_keys(config, workflow_dir);
    crate::infra::build_json_object_grammar_with_keys(&bool_keys, &string_keys)
}

/// Ключи JSON-контракта факт-экстрактора: boolean-факты (без values) +
/// enum-факты/строковые output_fields + фаза. Единый источник для гибридной
/// и JSON-only грамматик — расхождение ключей между попытками недопустимо.
fn facts_json_keys(config: &WorkflowConfig, workflow_dir: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let facts = resolve_facts(config, workflow_dir);
    let output_fields = resolve_output_fields(config, workflow_dir);
    let phases = resolve_phases(config, workflow_dir);
    // Boolean-факты (без values) идут в bool-ключи грамматики; enum-факты
    // (с values) — в string-ключи (грамматика даёт свободную строку, точное
    // значение валидируется normalize_enum_facts в nodes.rs).
    let bool_keys = bool_fact_ids(config, workflow_dir);
    let mut string_keys: Vec<String> = facts
        .iter()
        .filter(|f| !f.values.is_empty())
        .map(|f| f.id.clone())
        .collect();
    string_keys.extend(
        output_fields
            .iter()
            .filter(|f| f.field_type != "boolean")
            .map(|f| f.id.clone()),
    );
    if !phases.is_empty() {
        string_keys.push("phase".to_string());
    }
    (bool_keys, string_keys)
}

/// Прочитать внешний контракт фактов (`config.facts_file`) из папки workflow.
///
/// Раньше ошибки чтения/парсинга здесь молча проглатывались (`if let Ok`): сломанный
/// facts.yaml превращался в пустой контракт, экстрактор уходил в пустой JSON и
/// workflow падал с «Не удалось извлечь факты даже после повтора» — без единого
/// упоминания настоящей причины. Теперь причина называется сразу и с путём к файлу.
fn load_facts_file(facts_file: &str, workflow_dir: Option<&Path>) -> Option<FactsFile> {
    let ext_path = workflow_dir?.join(facts_file);
    let content = match fs::read_to_string(&ext_path) {
        Ok(content) => content,
        Err(e) => {
            log::error!(
                "[fact_extractor] Не удалось прочитать контракт фактов {}: {}",
                ext_path.display(),
                e
            );
            return None;
        }
    };
    match serde_yaml::from_str::<FactsFile>(&content) {
        Ok(ext) => Some(ext),
        Err(e) => {
            log::error!(
                "[fact_extractor] Ошибка парсинга контракта фактов {}: {}",
                ext_path.display(),
                e
            );
            None
        }
    }
}

pub(crate) fn resolve_facts(config: &WorkflowConfig, workflow_dir: Option<&Path>) -> Vec<FactDef> {
    if !config.facts.is_empty() {
        return config.facts.clone();
    }
    if let Some(ref facts_file) = config.facts_file {
        if let Some(ext) = load_facts_file(facts_file, workflow_dir) {
            return ext.facts;
        }
    }
    vec![]
}

fn resolve_output_fields(
    config: &WorkflowConfig,
    workflow_dir: Option<&Path>,
) -> Vec<OutputFieldDef> {
    if let Some(ref facts_file) = config.facts_file {
        if let Some(ext) = load_facts_file(facts_file, workflow_dir) {
            return ext.output_fields;
        }
    }
    vec![]
}

pub(crate) fn resolve_phases(config: &WorkflowConfig, workflow_dir: Option<&Path>) -> Vec<FactDef> {
    if !config.phases.is_empty() {
        return config.phases.clone();
    }
    if let Some(ref facts_file) = config.facts_file {
        if let Some(ext) = load_facts_file(facts_file, workflow_dir) {
            return ext.phases;
        }
    }
    vec![]
}

fn resolve_extractor_prompt(
    config: &WorkflowConfig,
    workflow_dir: Option<&Path>,
) -> Option<String> {
    if config.extractor_prompt.is_some() {
        return config.extractor_prompt.clone();
    }
    if let Some(ref facts_file) = config.facts_file {
        if let Some(ext) = load_facts_file(facts_file, workflow_dir) {
            return ext.extractor_prompt;
        }
    }
    None
}

fn build_list(items: &[FactDef]) -> String {
    items
        .iter()
        .map(|f| {
            let text = f.criteria.as_deref().unwrap_or("");
            let mut lines: Vec<&str> = text.lines().collect();
            if lines.len() <= 1 {
                return format!("- \"{}\": {}", f.id, text);
            }
            let first = lines.remove(0);
            let rest: Vec<String> = lines
                .iter()
                .map(|l| {
                    if l.trim().is_empty() {
                        l.to_string()
                    } else {
                        format!("  {}", l)
                    }
                })
                .collect();
            format!("- \"{}\": {}\n{}", f.id, first, rest.join("\n"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn build_default_prompt(
    facts: &[FactDef],
    phases: &[FactDef],
    output_fields: &[OutputFieldDef],
    user_message: &str,
    signals: &str,
    history: &str,
) -> String {
    let facts_list = build_list(facts);
    let phases_list = build_list(phases);

    let mut prompt =
        r#"Ты — системный анализатор. Прочитай переписку сессии и сигналы."#.to_string();

    if !phases_list.is_empty() {
        prompt.push_str(&format!(
            "\n\n### Фазы (выбери ОДНУ на основе сигналов сессии, а НЕ на основе сообщения)\n{}\n\nПравило выбора фазы: если в сигналах нет поля \"phase\" — ставь \"data_collection\".",
            phases_list
        ));
    }
    if !facts_list.is_empty() {
        prompt.push_str(&format!("\n\n### Факты (значение по критерию: true/false либо строка строго из перечисленных вариантов; определяй по сообщению пользователя и по истории переписки)\n{}", facts_list));
    }

    prompt.push_str(CRITERIA_INTERPRETATION_BLOCK);

    let signals_trimmed = signals.trim();
    if !signals_trimmed.is_empty() && signals_trimmed != "[]" && signals_trimmed != "null" {
        prompt.push_str(&format!(
            "\n\nСигналы сессии (используй для выбора фазы):\n{}",
            signals
        ));
    }

    prompt.push_str("\n\nФормат ответа (ТОЛЬКО JSON, без пояснений):\n{");
    let mut keys = Vec::new();
    for f in facts {
        if f.values.is_empty() {
            keys.push(format!("\"{}\": boolean", f.id));
        } else {
            let vals = f
                .values
                .iter()
                .map(|v| format!("\"{}\"", v))
                .collect::<Vec<_>>()
                .join(" | ");
            keys.push(format!("\"{}\": {}", f.id, vals));
        }
    }
    for f in output_fields {
        let t = if f.field_type == "boolean" {
            "boolean"
        } else {
            "string"
        };
        keys.push(format!("\"{}\": {}", f.id, t));
    }
    if !phases.is_empty() {
        keys.push("\"phase\": \"название_фазы\"".to_string());
    }
    prompt.push_str(&keys.join(", "));
    prompt.push_str("}\n\n");

    // Переписка целиком — ОДИН блок, без дублей: текущее сообщение юзера уже
    // является последним в истории, поэтому отдельно его не дублируем.
    let msg_block = if !history.trim().is_empty()
        && history.trim() != "[]"
        && history.trim() != "null"
    {
        format!(
            "### История переписки сессии (последнее сообщение — текущее; оценивай факты прежде всего по нему, но учитывай весь разговор, включая предложения агентов и реакцию юзера на них)\n{}",
            history
        )
    } else {
        format!("Сообщение пользователя:\n{}", user_message)
    };
    prompt.push_str(&msg_block);
    prompt.push_str("\n\nОтветь ТОЛЬКО JSON, без пояснений.");

    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::{GrammarSpec, LlamaEngine, LlmMessage, ModelParams};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn engine_dir_from_app_config() -> PathBuf {
        let config_path = std::env::var("APPDATA")
            .expect("APPDATA")
            .parse::<PathBuf>()
            .expect("APPDATA path")
            .join("com.kingorch.app")
            .join("app_config.json");
        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(config_path).expect("app_config.json"),
        )
        .expect("app config json");
        PathBuf::from(
            config
                .get("llamacpp_dir")
                .and_then(|value| value.as_str())
                .expect("llamacpp_dir"),
        )
    }

    fn parse_generated_json(text: &str, reasoning: &str) -> Option<serde_json::Value> {
        [text, reasoning].into_iter().find_map(|channel| {
            let start = channel.find('{')?;
            let end = channel.rfind('}')? + 1;
            serde_json::from_str(&channel[start..end]).ok()
        })
    }

    // Гейты плана 01.11.26: попытка 1 — гибрид с авто-потолком от бюджетов
    // движка (единый SSOT с signal-агентами и fused-группами), попытка 2 —
    // JSON-only без think. Канал отказа «бюджет сгорел в незакрытом <think>»
    // устранён в обеих попытках разными средствами: границей в первой,
    // структурным запретом во второй. Фиксированных 300 симв. здесь нет
    // (откат G1): потолок — МАКСИМУМ, вычисленный от бюджетов.
    #[test]
    fn extractor_grammars_attempt1_bounded_attempt2_json_only() {
        let config = WorkflowConfig {
            facts: vec![
                FactDef { id: "has_problem".to_string(), ..Default::default() },
                FactDef {
                    id: "somatic_presence".to_string(),
                    values: vec!["emotional".to_string(), "somatic".to_string()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        // Боевые бюджеты (max_gen_tokens=2048, reasoning_budget=1500):
        // потолок одного черновика — 3000 симв. Ключи в GBNF экранированы
        // (\"key\"), поэтому ассертим без кавычек.
        let hybrid = build_facts_grammar(&config, None, 2048, 1500);
        assert!(hybrid.contains("root ::= think-block json-object"), "{}", hybrid);
        // Звеньями ≤ 2000: `{0,3000}` движок молча превращает в `{0,}`.
        assert!(
            hybrid.contains("think-char{0,2000} think-char{0,1000}"),
            "нет авто-потолка: {}",
            hybrid
        );
        assert!(
            crate::infra::repetitions_engine_unbounds(&hybrid).is_empty(),
            "движок снимет потолок: {:?}",
            crate::infra::repetitions_engine_unbounds(&hybrid)
        );
        assert!(hybrid.contains("has_problem"), "{}", hybrid);
        assert!(hybrid.contains("somatic_presence"), "{}", hybrid);
        // Строгий строковый класс в обеих попытках: raw «<» в значениях
        // запрещён — Ornith не может открыть <think> внутри значения факта
        // (llama.cpp#15000: сервер держит дельты до закрытия think →
        // «0 токенов, MAX_TOKENS», лог юзера 01.11.26).
        assert!(
            hybrid.contains("string-char ::= [^\"\\\\<] | escape"),
            "гибрид пропускает think-smuggle в значениях: {}",
            hybrid
        );

        // rb=0 — потолок от общего бюджета генерации: (2048-256)*2 = 3584.
        let no_cap = build_facts_grammar(&config, None, 2048, 0);
        assert!(
            no_cap.contains("think-char{0,2000} think-char{0,1584}"),
            "{}",
            no_cap
        );

        let json_only = build_facts_grammar_json_only(&config, None);
        assert!(
            !json_only.contains("<think>"),
            "в ретрае think должен быть структурно невозможен: {}",
            json_only
        );
        // Канал smuggle в ретрае тоже закрыт: без запрета «<» ретрай умирал
        // так же, как гибрид (модель открывала <think> в значении).
        assert!(
            json_only.contains("string-char ::= [^\"\\\\<] | escape"),
            "ретрай пропускает think-smuggle в значениях: {}",
            json_only
        );
        assert!(json_only.contains("has_problem"), "{}", json_only);
        assert!(json_only.contains("somatic_presence"), "{}", json_only);
    }

    #[test]
    #[ignore]
    fn fact_extractor_hybrid_grammar_disable_reasoning_comparison() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");
        let workflow_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("agents/psychotherapist/transitions");
        let config = WorkflowConfig {
            facts_file: Some("facts.yaml".into()),
            ..Default::default()
        };
        let facts = resolve_facts(&config, Some(&workflow_dir));
        let phases = resolve_phases(&config, Some(&workflow_dir));
        let user_message = "User: в последнее время мне трудно поддерживать порядок в задачах.\nSession signals: []";
        let prompt = build_default_prompt(&facts, &phases, &[], user_message, "[]", "");
        let grammar = build_facts_grammar(&config, Some(&workflow_dir), 8192, 1500);
        let engine = LlamaEngine::new(
            &engine_dir_from_app_config(),
            &model_path,
            8192,
            false,
            false,
            1500,
            &|message| println!("ENGINE: {}", message),
            |_| {},
        )
        .expect("engine start");
        let messages = vec![
            LlmMessage {
                role: "system".to_string(),
                content: prompt,
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: user_message.to_string(),
                ..Default::default()
            },
        ];

        for disable_reasoning in [true, false] {
            engine.set_grammar(Some(GrammarSpec {
                gbnf: Some(grammar.clone()),
                json_schema: None,
            }));
            let label = format!("disable_reasoning={}", disable_reasoning);
            match engine.generate_chat(
                &messages,
                512,
                &ModelParams::default(),
                "Auto",
                disable_reasoning,
                Arc::new(AtomicBool::new(false)),
                &format!("test:fact_extractor_comparison:{}", disable_reasoning),
                None,
                |_, _| {},
                |message| println!("{}: {}", label, message),
            ) {
                Ok(result) => {
                    let parsed = parse_generated_json(&result.text, &result.reasoning);
                    println!(
                        "RESULT {}: generation=ok json={} text_len={} reasoning_len={}",
                        label,
                        parsed.is_some(),
                        result.text.len(),
                        result.reasoning.len()
                    );
                    println!("TEXT {}: {}", label, result.text);
                    println!("REASONING {}: {}", label, result.reasoning);
                    println!("JSON {}: {}", label, parsed.unwrap_or(serde_json::Value::Null));
                }
                Err(error) => {
                    println!("RESULT {}: generation=error error={}", label, error);
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn test_extractor_somatic_presence_none_for_emotional_complaint() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");

        // Единый источник правды — реальный facts.yaml. Никаких копий критериев в тесте.
        let workflow_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("agents/psychotherapist/transitions");
        let config = WorkflowConfig {
            facts_file: Some("facts.yaml".into()),
            ..Default::default()
        };
        let facts = resolve_facts(&config, Some(&workflow_dir));
        let phases = resolve_phases(&config, Some(&workflow_dir));
        assert!(
            !facts.is_empty(),
            "facts.yaml не загрузился из {:?}",
            workflow_dir
        );
        let signals = "[]";
        let user_msg = "User: наблюдаю сниженное настроение и упадок сил, интерес к привычным занятиям пропал, ничего не радует. ощущение безысходности и подавленности без видимой внешней причины.
Session signals: []";

        let prompt = build_default_prompt(&facts, &phases, &[], user_msg, signals, "");

        // Print the full prompt for inspection
        println!("=== PROMPT ({}) ===", prompt.len());
        println!("{}", prompt);
        println!("=== END PROMPT ===");

        let engine_dir =
            crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir());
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

        let msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: prompt,
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: user_msg.to_string(),
                ..Default::default()
            },
        ];

        let cancel = Arc::new(AtomicBool::new(false));
        let gen = engine
            .generate_chat(
                &msgs,
                256,
                &ModelParams::default(),
                "Auto",
                false,
                cancel,
                "test:fact_extractor",
                None,
                |_, _| {},
                |_| {},
            )
            .unwrap();
        let response = gen.text;

        println!("=== RAW RESPONSE ===");
        println!("{}", response);
        println!("=== END RESPONSE ===");

        // Extract JSON from response — find first { and last }
        let cleaned: String = {
            let s = response.trim();
            let start = s.find('{').unwrap_or(0);
            let end = s.rfind('}').map(|i| i + 1).unwrap_or(s.len());
            s[start..end].to_string()
        };

        let parsed: serde_json::Value = serde_json::from_str(&cleaned)
            .unwrap_or_else(|e| panic!("Failed to parse JSON from response '{}': {}", cleaned, e));

        println!("=== PARSED JSON ===");
        println!("{:#}", parsed);
        println!("=== END JSON ===");

        let somatic = parsed
            .get("somatic_presence")
            .and_then(|v| v.as_str())
            .unwrap_or("new");

        assert_eq!(
            somatic, "none",
            "somatic_presence должен быть 'none' для чисто эмоциональной жалобы, но получен '{}'",
            somatic
        );
    }

    #[test]
    #[ignore]
    fn test_extractor_somatic_presence_history_when_no_new_somatic_in_history() {
        let model_path =
            std::env::var("TEST_MODEL_PATH").expect("Set TEST_MODEL_PATH to a GGUF file path");

        // Единый источник правды — реальный facts.yaml. Никаких копий критериев в тесте.
        let workflow_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("agents/psychotherapist/transitions");
        let config = WorkflowConfig {
            facts_file: Some("facts.yaml".into()),
            ..Default::default()
        };
        let facts = resolve_facts(&config, Some(&workflow_dir));
        let phases = resolve_phases(&config, Some(&workflow_dir));
        assert!(
            !facts.is_empty(),
            "facts.yaml не загрузился из {:?}",
            workflow_dir
        );
        let signals = "[]";

        // Имитируем реальный вход узла extract_facts: текущее сообщение (User:) +
        // история сессии (Session history:). В истории УЖЕ есть соматика (msg_0),
        // а текущее сообщение — лишь ответ на сценарии, без НОВЫХ телесных жалоб.
        let history = r#"[{"type":"message","author":"user","content":"периодически болит голова с одной стороны и напряжена шея, бывает дискомфорт в области живота по утрам."},{"type":"message","author":"system","content":"Предложены сценарии проработки."}]"#;
        let user_msg = format!(
            "User: сценарий 1 не подходит. предпочитаю действовать самостоятельно.\nсценарий 2 не про моё.\nсценарий 3 мимо.\nответы:\n1. близких родственников нет в живых.\n2. затрудняюсь ответить.\n3. возможно, сложно принять состояние своего здоровья.\n\nSession history (последние сообщения сессии): {}",
            history
        );

        let prompt = build_default_prompt(&facts, &phases, &[], &user_msg, signals, "");

        println!("=== PROMPT ({}) ===", prompt.len());
        println!("{}", prompt);
        println!("=== END PROMPT ===");

        let engine_dir =
            crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir());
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

        let msgs = vec![
            LlmMessage {
                role: "system".to_string(),
                content: prompt,
                ..Default::default()
            },
            LlmMessage {
                role: "user".to_string(),
                content: user_msg.clone(),
                ..Default::default()
            },
        ];

        let cancel = Arc::new(AtomicBool::new(false));
        let gen = engine
            .generate_chat(
                &msgs,
                256,
                &ModelParams::default(),
                "Auto",
                false,
                cancel,
                "test:fact_extractor",
                None,
                |_, _| {},
                |_| {},
            )
            .unwrap();
        let response = gen.text;

        println!("=== RAW RESPONSE ===");
        println!("{}", response);
        println!("=== END RESPONSE ===");

        let cleaned: String = {
            let s = response.trim();
            let start = s.find('{').unwrap_or(0);
            let end = s.rfind('}').map(|i| i + 1).unwrap_or(s.len());
            s[start..end].to_string()
        };

        let parsed: serde_json::Value = serde_json::from_str(&cleaned)
            .unwrap_or_else(|e| panic!("Failed to parse JSON from response '{}': {}", cleaned, e));

        println!("=== PARSED JSON ===");
        println!("{:#}", parsed);
        println!("=== END JSON ===");

        let somatic = parsed
            .get("somatic_presence")
            .and_then(|v| v.as_str())
            .unwrap_or("new");

        assert_eq!(
            somatic, "history",
            "somatic_presence должен быть 'history', когда в текущем сообщении НЕТ НОВЫХ соматических жалоб (соматика уже была в истории), но получен '{}'",
            somatic
        );
    }
}
