use serde_json;

fn extract_json_block(text: &str) -> Option<String> {
    let text = clean_thought_tags(text);
    let mut first_fenced: Option<String> = None;
    let mut search_pos = 0;

    while let Some(start) = text[search_pos..].find("```json") {
        let abs_start = search_pos + start + 7;
        if let Some(end) = text[abs_start..].find("```") {
            let block = text[abs_start..abs_start + end].trim().to_string();
            if first_fenced.is_none() {
                first_fenced = Some(block.clone());
            }
            // Prefer blocks that contain a target or tool action
            if block.contains("\"target\"") || block.contains("\"tool\"") {
                return Some(block);
            }
            search_pos = abs_start + end + 3;
        } else {
            // Незакрытый ```json-фенс: конверт оборван (обычно лимитом токенов).
            // Содержимое до конца текста всё равно отдаём парсеру: ArgsLost
            // (Truncated) разберёт состояние правдиво. Раньше обрыв схлопывался
            // в None — тул-ветка не видела даже факта tool-call.
            let partial = text[abs_start..].trim();
            if partial.contains("\"target\"") || partial.contains("\"tool\"") {
                return Some(partial.to_string());
            }
            if first_fenced.is_none() && !partial.is_empty() {
                first_fenced = Some(partial.to_string());
            }
            break;
        }
    }

    if let Some(block) = first_fenced {
        return Some(block);
    }

    // Не-fenced: собираем все кандидаты {…} с учётом вложенности (скобки внутри
    // JSON-строк не считаются) и берём ПОСЛЕДНИЙ валидный JSON. Итоговый JSON
    // модели идёт в конце ответа, а первая {…} из прозы/размышлений может быть
    // мусором (например, при парсинге склеенного continuation_raw + нового ответа).
    for (start, end) in balanced_object_slices(&text).iter().rev() {
        let candidate = &text[*start..=*end];
        if serde_json::from_str::<serde_json::Value>(candidate).is_ok() {
            return Some(candidate.trim().to_string());
        }
    }
    None
}

/// Сканнер сбалансированных `{…}` (string/escape-aware): возвращает срезы
/// (start, end) ВКЛЮЧИТЕЛЬНО для КАЖДОГО верхнеуровневого объекта, продолжая
/// скан с `end+1`. Незакрытый `{` прекращает сбор закрытых кандидатов (дальше
/// по тексту закрытого объекта появиться не может).
/// Общая база extract_json_block (не-fenced путь) и разбора двухобъектного
/// конверта (Баг B, 21.11.2026): `{"thought": …}` + `{"tool": …}` двумя
/// объектами — оба среза должны попасть в разбор.
fn balanced_object_slices(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut slices = Vec::<(usize, usize)>::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let start = i;
            let mut depth = 0u32;
            let mut in_str = false;
            let mut esc = false;
            let mut closed_at: Option<usize> = None;
            let mut j = i;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                closed_at = Some(j);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
            match closed_at {
                Some(end) => {
                    slices.push((start, end));
                    i = end + 1;
                    continue;
                }
                // Незакрытая скобка: дальше корректных кандидатов не будет
                None => break,
            }
        }
        i += 1;
    }
    slices
}

pub fn is_valid_json_action(text: &str) -> bool {
    if let Some(json_str) = extract_json_block(text) {
        serde_json::from_str::<serde_json::Value>(&json_str)
            .or_else(|_| serde_json::from_str(&json_str.replace('\n', " ").replace('\r', "")))
            .is_ok()
    } else {
        false
    }
}

/// Строгая проверка СТРУКТУРНОЙ ПОЛНОТЫ JSON-ответа — для гейта докачки
/// (`cutoff_continuation_conditions`). Валидно, только если ВЕСЬ ответ является
/// JSON либо содержит ЗАКРЫТЫЙ ```json-фенс с валидным JSON внутри.
///
/// Рыхлая `is_valid_json_action` для гейта не годится: `extract_json_block`
/// вытаскивает {...} из любого места текста — случайный объект в прозе
/// обрезанного ответа закрывал бы докачку (граница №1 ревью специалиста,
/// 14.11.2026). Здесь же «валидно» = «структурная единица (конверт или весь
/// текст) завершена», а не «где-то в тексте есть парсабельный JSON».
pub fn is_complete_json_response(text: &str) -> bool {
    let cleaned = clean_thought_tags(text);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Весь текст — JSON (голый конверт без оградок).
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return true;
    }
    // Закрытый ```json-фенс с валидным JSON внутри (конверт тул-вызова завершён).
    if let Some((_, rest)) = trimmed.split_once("```json") {
        if let Some((block, _)) = rest.split_once("```") {
            if serde_json::from_str::<serde_json::Value>(block.trim()).is_ok() {
                return true;
            }
        }
    }
    false
}

/// МЕХАНИЧЕСКИЙ признак «обрыв внутри ```json-конверта»: открывающая оградка
/// ```json присутствует, закрывающей ``` после неё нет — конверт структурно
/// не завершён (модель отрезана по лимиту токенов посреди конверта).
///
/// Приоритет над пунктуационной эвристикой `is_final_text`: обрывок конверта
/// может заканчиваться кавычкой (`... { "tool": "x", "args": { "`), и тогда
/// «пунктуационно завершённый» текст ложно признавался финалом, а обрезанный
/// JSON-конверт уходил пользователю как ответ (баг №3, лог 01.11.26). Здесь
/// НЕ эвристика по содержимому: оградка — это ФОРМАТ, её незакрытость
/// детерминирована, догадок не требует.
#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn has_unclosed_json_fence(text: &str) -> bool {
    match text.rfind("```json") {
        None => false,
        Some(open) => text[open + "```json".len()..].find("```").is_none(),
    }
}

fn is_valid_tool_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() { return false; }
    let invalid = ["none", "null", "n/a", "reply", "нет", "no", "nobody", "nothing", "undefined"];
    !invalid.contains(&lower.as_str())
}

pub fn extract_think_content(text: &str) -> Vec<String> {
    let mut thoughts = Vec::new();
    if let Ok(re) = regex::Regex::new(r"(?s)<think[^>]*>(.*?)</think\s*>") {
        for cap in re.captures_iter(text) {
            if let Some(m) = cap.get(1) {
                let c = m.as_str().trim().to_string();
                if !c.is_empty() { thoughts.push(c); }
            }
        }
    }
    if thoughts.is_empty() {
        if let Ok(re) = regex::Regex::new(r"(?s)<think[^>]*>\s*(.+)$") {
            if let Some(cap) = re.captures(text) {
                if let Some(m) = cap.get(1) {
                    let c = m.as_str().trim().to_string();
                    if !c.is_empty() { thoughts.push(c); }
                }
            }
        }
    }
    thoughts
}

pub fn extract_thought_from_partial_json(text: &str) -> Option<String> {
    if let Some(json_str) = extract_json_block(text) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json_str)
            .or_else(|_| serde_json::from_str(&json_str.replace('\n', " ").replace('\r', ""))) 
        {
            if let Some(thought) = val.get("thought").and_then(|v| v.as_str()) {
                return Some(thought.to_string());
            }
        }
    }
    if let Ok(re) = regex::Regex::new(r#"(?is)"thought"\s*:\s*"(.*?)(?:"\s*(?:\}|,)|$)"#) {
        if let Some(cap) = re.captures(text) {
            if let Some(m) = cap.get(1) {
                let thought = decode_json_escapes(m.as_str());
                if !thought.trim().is_empty() { return Some(thought); }
            }
        }
    }
    None
}

pub fn clean_thought_tags(text: &str) -> String {
    let mut result = text.to_string();
    // Реальный формат Gemma: `<|channel>KIND\n` открывает канал, `<channel|>`
    // (или `</|channel>`) закрывает его и переключает на контент. KIND — до
    // первого `\n` или `<` (модель часто не ставит `>` после KIND).
    // Вырезаем весь канал целиком вместе с содержимым.
    if let Ok(re) = regex::Regex::new(r"(?s)<\|channel>[^\n<]*[\s\S]*?(?:<channel\|>|</\|channel>[^\n<]*>)") {
        result = re.replace_all(&result, "").to_string();
    }
    // Открывающий маркер без закрытия (в конце потока)
    result = result.replace("<|channel>", "");
    // Закрывающие маркеры (оба варианта)
    result = result.replace("<channel|>", "").replace("</|channel>", "");
    // Маркер поворота
    result = result.replace("<|turn>", "");
    if let Ok(re) = regex::Regex::new(r"(?s)<think[^>]*>.*?</think\s*>") {
        result = re.replace_all(&result, "").to_string();
    }
    if let Ok(re) = regex::Regex::new(r"(?s)<think[^>]*>.*$") {
        result = re.replace_all(&result, "").to_string();
    }
    if let Ok(re) = regex::Regex::new(r"<think\s*/>") {
        result = re.replace_all(&result, "").to_string();
    }
    result = result.replace("</start_of_turn>", "").replace("<start_of_turn>", "");
    result = result.replace("<audio|>", "").replace("<video|>", "").replace("<image|>", "");
    // Артефакт: слово "thought"/"json", оставшееся в начале после вырезки
    // тегов (модель иногда пишет его как обычный текст).
    if let Ok(re) = regex::Regex::new(r"(?i)^\s*thought\s*\n?") {
        result = re.replace(&result, "").to_string();
    }
    if let Ok(re) = regex::Regex::new(r"(?i)^\s*json\s*\n?") {
        result = re.replace(&result, "").to_string();
    }
    result.trim().to_string()
}

pub struct ParsedOrchestratorResponse {
    pub target: String,
    pub content: String,
    pub thought: String,
}

/// Пытается распарсить JSON, предварительно экранируя ЖИВЫЕ control-символы
/// (реальные `\n`/`\r`/`\t`, не пары `\\n`) — llama.cpp отдаёт content больших
/// инструментов многострочным raw-текстом, и Rust-`serde_json` их отвергает.
/// Экранирование ТОЛЬКО ВНУТРИ строковых литералов (string-aware): структурные
/// переводы строк между токенами — валидный JSON-whitespace и трогать нельзя
/// (глобальная замена превратила бы их в `\n`-литералы и сломала бы парс).
/// Замена не на пробел, а на экранированную последовательность: контент
/// сохраняется, а не сплющивается (паттерн hermes `json.loads(strict=False)`).
fn parse_json_tolerant_block(json_str: &str) -> Option<serde_json::Value> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) {
        return Some(v);
    }
    // Проходим байты, отслеживая in_str/esc (тот же паттерн, что в
    // extract_json_block); внутри строки экранируем живые CR/LF/TAB.
    // Уже-экранированные `\\n` (два символа) сканнер распознаёт и НЕ трогает.
    let mut escaped = Vec::<u8>::with_capacity(json_str.len() + 32);
    let bytes = json_str.as_bytes();
    let mut in_str = false;
    let mut esc = false;
    for &b in bytes {
        if in_str {
            if esc {
                escaped.push(b);
                esc = false;
            } else if b == b'\\' {
                escaped.push(b);
                esc = true;
            } else {
                match b {
                    b'"' => {
                        escaped.push(b);
                        in_str = false;
                    }
                    b'\n' => escaped.extend_from_slice(b"\\n"),
                    b'\r' => escaped.extend_from_slice(b"\\r"),
                    b'\t' => escaped.extend_from_slice(b"\\t"),
                    _ => escaped.push(b),
                }
            }
        } else {
            escaped.push(b);
            if b == b'"' {
                in_str = true;
            }
        }
    }
    let escaped = String::from_utf8_lossy(&escaped);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&escaped) {
        return Some(v);
    }
    None
}

/// Результат сканирования текста в поисках объекта `arguments` (fallback-путь
/// парсинга конверта, когда tolerant-парсер не справился с целым конвертом).
/// Различает три исхода потери — раньше все они схлопывались в `None`, и тул
/// тихо получал `Value::Null`, а модель получала ЛОЖНЫЙ сигнал «аргументы не
/// переданы», чиня не то (прогон 04.11.2026 01:33–01:40, excel_apply ×2).
pub(crate) enum ArgsScan {
    /// Сбалансированный валидный JSON-объект найден и распарсен.
    Found(serde_json::Value),
    /// Есть начатый `{`, но сбалансированного конца нет — обрыв (обычно лимит токенов).
    Truncated,
    /// Сбалансированный объект найден, но serde его не взял — невалидное содержимое.
    Invalid {
        /// Абсолютная позиция ошибки (serde column относительно начала текста).
        offset: usize,
    },
    /// Ни одного `{`-кандидата в тексте нет.
    NotFound,
}

/// Сканнер сбалансированного JSON-объекта `arguments` из не-Fenced текста:
/// depth-aware, со string/escape-состоянием, НЕ не-жадный regex `\{.*?\}`
/// (который резал объект на первой `}` внутри content).
fn scan_arguments_object(text: &str) -> ArgsScan {
    let bytes = text.as_bytes();
    let mut search = 0usize;
    let mut last_invalid: Option<usize> = None;
    while let Some(rel) = bytes[search..].iter().position(|&b| b == b'{') {
        let start = search + rel;
        let mut depth = 0u32;
        let mut in_str = false;
        let mut esc = false;
        let mut j = start;
        let mut closed_at: Option<usize> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if in_str {
                if esc {
                    esc = false;
                } else if b == b'\\' {
                    esc = true;
                } else if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            closed_at = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        match closed_at {
            Some(end) => {
                // От объекта arguments ожидаем валидный JSON — простой пробой
                // serde-парса, иначе (мусор из прозы) идём дальше.
                match serde_json::from_str::<serde_json::Value>(&text[start..=end]) {
                    Ok(v) => {
                        // Инвариант (Баг B, 21.11.2026): объект-мысль — первый
                        // объект двухобъектного конверта — НИКОГДА не становится
                        // arguments: иначе тул получает arguments={"thought":…}
                        // и «prompt_en пуст» ×3 → abort. Мысль не несёт
                        // tool/name/arguments/arg — пропускаем и сканируем
                        // дальше (обрыв после неё → честный ArgsLost/Truncated).
                        let has_action_keys = v.get("tool").is_some()
                            || v.get("name").is_some()
                            || v.get("arguments").is_some()
                            || v.get("arg").is_some();
                        let is_thought_only = v.get("thought").is_some() && !has_action_keys;
                        if is_thought_only {
                            search = end + 1;
                            continue;
                        }
                        return ArgsScan::Found(v);
                    }
                    Err(e) => {
                        // serde даёт колонку ошибки внутри среза — переводим в
                        // абсолютную позицию для диагностики модели.
                        last_invalid = Some(start + e.column());
                        search = end + 1;
                    }
                }
            }
            // Обрыв: дальше по тексту закрытого объекта появиться не может.
            None => return ArgsScan::Truncated,
        }
    }
    match last_invalid {
        Some(offset) => ArgsScan::Invalid { offset },
        None => ArgsScan::NotFound,
    }
}

/// Фрагмент текста вокруг позиции ошибки, вычищенный от переносов — для
/// вставки в однострочное диагностическое сообщение.
fn fragment_around(text: &str, offset: usize) -> String {
    let start = offset.saturating_sub(80);
    let end = (offset + 160).min(text.len());
    // Ограничение по границе символа (offset из e.column() — байтовая колонка).
    let mut end = end;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut start = start;
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    text[start..end]
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

/// Результат разбора tool-конверта. `ArgsLost` — явное состояние «тул опознан,
/// но arguments прочитать не удалось»: НЕ диспетчеризуется в тул (ложный сигнал
/// «ops обязателен» исчезает как класс), а возвращается модели правдивая
/// диагностика (§00.2: отказ устранён добавлением отсутствующего состояния).
#[derive(Debug)]
pub enum ToolCallParse {
    None,
    Call {
        tool: String,
        arguments: serde_json::Value,
        thought: String,
    },
    ArgsLost {
        tool: String,
        thought: String,
        /// Человекочитаемая причина потери (обрыв / невалидный JSON с позицией / нет поля).
        diagnostic: String,
    },
}

/// Разбор ПОСЛЕДОВАТЕЛЬНОСТИ top-level объектов (Баг B, 21.11.2026): часть
/// моделей (Qwen3.8-класс, инцидент юзера 00:40–00:44 21.11.2026) эмитит
/// tool-конверт ДВУМЯ объектами — `{"thought": "…"}` + перенос + `{"tool": …,
/// "arguments": {…}}`. Прежний tolerant-парс целого блока падал на «двух
/// склеенных объектах», фолбэк-сканнер хватал ПЕРВЫЙ сбалансированный объект
/// (мысль) как arguments — тул получал `arguments={"thought":…}` и «prompt_en
/// пуст» ×3 → abort. SSOT-инвариант: конверт = ПОСЛЕДНИЙ объект с ключом
/// `tool`/`name`; thought собирается из всех объектов с ключом `thought`.
///
/// Возвращает решение только при найденном конверте (Call; невалидное имя или
/// нативный `{"name":…}` без arguments → None). Конверта среди разобранных
/// объектов нет → None (вызывающий код падает в regex-фолбэк, который видит
/// и обрезанный хвост конверта).
fn parse_tool_call_from_object_sequence(json_str: &str, slices: &[(usize, usize)]) -> ToolCallParse {
    let mut envelope_val: Option<serde_json::Value> = None;
    let mut envelope_has_legacy_key = false;
    let mut thought_parts: Vec<String> = Vec::new();

    for (start, end) in slices {
        let Some(val) = parse_json_tolerant_block(&json_str[*start..=*end]) else {
            // Закрытый, но невалидный объект — конвертом быть не может;
            // regex-фолбэк (если дойдёт) честно отработает обрыв.
            continue;
        };
        // `tool` внутри СТРОКИ мысли конвертом не является: ключи смотрим
        // только на верхнем уровне разобранного объекта.
        let has_tool_key = val.get("tool").is_some();
        let has_name_key = val.get("name").is_some();
        if has_tool_key || has_name_key {
            // Последний побеждает: итоговый JSON модели идёт в конце ответа.
            envelope_has_legacy_key = has_tool_key;
            envelope_val = Some(val.clone());
        }
        if let Some(t) = val.get("thought").and_then(|t| t.as_str()) {
            thought_parts.push(t.to_string());
        }
    }

    let Some(val) = envelope_val else {
        return ToolCallParse::None;
    };
    let Some(tool) = val
        .get("tool")
        .or_else(|| val.get("name"))
        .and_then(|v| v.as_str())
    else {
        return ToolCallParse::None;
    };
    if !is_valid_tool_name(tool) {
        return ToolCallParse::None;
    }
    let explicit_args = val.get("arguments").cloned().or_else(|| val.get("arg").cloned());
    // Нативный OpenAI-конверт {"name": …} обязан нести arguments/arg — иначе
    // это посторонний JSON с ключом name (тот же гард, что в однообъектном пути).
    if !envelope_has_legacy_key && explicit_args.is_none() {
        return ToolCallParse::None;
    }
    let args = explicit_args.unwrap_or_else(|| {
        // Легаси-конверт без arguments: arguments = объект без служебных ключей,
        // пустота = `{}` — thought-объект диспетчеризации не подменяет.
        if let Some(obj) = val.as_object() {
            let mut m = obj.clone();
            m.remove("tool");
            m.remove("name");
            m.remove("thought");
            serde_json::Value::Object(m)
        } else {
            serde_json::Value::Object(serde_json::Map::new())
        }
    });
    ToolCallParse::Call {
        tool: tool.to_string(),
        arguments: args,
        thought: thought_parts.join(" "),
    }
}

fn parse_tool_call_from_json(json_str: &str) -> ToolCallParse {
    // Путь последовательности (Баг B, 21.11.2026): ≥2 top-level объектов в
    // блоке — двухобъектный конверт `{"thought":…}`+`{"tool":…}`. Один срез =
    // прежняя однообъектная логика без изменений. None последовательности
    // (конверта нет / объект невалиден) падает в regex-фолбэк ниже — он видит
    // и обрезанный хвост второго объекта.
    let slices = balanced_object_slices(json_str);
    if slices.len() >= 2 {
        let seq = parse_tool_call_from_object_sequence(json_str, &slices);
        if !matches!(seq, ToolCallParse::None) {
            return seq;
        }
    }
    let parsed = parse_json_tolerant_block(json_str);
    if let Some(val) = parsed {
        let has_legacy_tool_key = val.get("tool").is_some();
        if let Some(tool) = val
            .get("tool")
            .or_else(|| val.get("name"))
            .and_then(|v| v.as_str())
        {
            if !is_valid_tool_name(tool) {
                return ToolCallParse::None;
            }
            let explicit_args = val.get("arguments").cloned().or_else(|| val.get("arg").cloned());
            // Нативный OpenAI-конверт {"name": ..., "arguments": ...} обязан нести
            // arguments/arg — иначе это не tool call, а посторонний JSON с ключом
            // "name" (ложное срабатывание, например финальный отчёт агента).
            if !has_legacy_tool_key && explicit_args.is_none() {
                return ToolCallParse::None;
            }
            let args = explicit_args.unwrap_or_else(|| {
                if let Some(obj) = val.as_object() {
                    let mut m = obj.clone();
                    m.remove("tool");
                    m.remove("thought");
                    if m.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::Object(m)
                    }
                } else {
                    serde_json::Value::Null
                }
            });
            let thought = val.get("thought").and_then(|v| v.as_str()).unwrap_or("").to_string();
            return ToolCallParse::Call {
                tool: tool.to_string(),
                arguments: args,
                thought,
            };
        }
    } else {
        // Fallback для сломанного serde-парса всего конверта: имя берём regex'ом,
        // а arguments — depth-aware сканнером (не-жадный `\{.*?\}` резал объект на
        // первой `}` внутри content, см. scan_arguments_object).
        let tool_re = regex::Regex::new(r#"(?is)"(?:tool|name)"\s*:\s*"([^"]+)""#).ok();
        if let Some(tool_cap) = tool_re.as_ref().and_then(|re| re.captures(json_str)) {
            let tool = match tool_cap.get(1) {
                Some(m) => m.as_str().to_string(),
                None => return ToolCallParse::None,
            };
            if !is_valid_tool_name(&tool) {
                return ToolCallParse::None;
            }
            let scan = scan_arguments_object(json_str);
            // Нативный OpenAI-конверт с "name" без распознанных arguments — не tool call.
            let has_name = regex::Regex::new(r#"(?i)"name"\s*:"#)
                .ok()
                .map(|re| re.is_match(json_str))
                .unwrap_or(false);
            let has_tool_key = regex::Regex::new(r#"(?i)"tool"\s*:"#)
                .ok()
                .map(|re| re.is_match(json_str))
                .unwrap_or(false);
            match scan {
                ArgsScan::Found(args) => {
                    // Сканнер возвращает ПЕРВЫЙ сбалансированный объект: в
                    // rescued-кейсе (мусор-объект перед конвертом ломает
                    // tolerant-парс целого блока) найденным оказывается сам
                    // конверт — тогда значением arguments обязано быть его
                    // поле `arguments`/`arg`, а не конверт целиком.
                    let args = match args.get("arguments").or_else(|| args.get("arg")) {
                        Some(inner)
                            if args.get("tool").is_some() || args.get("name").is_some() =>
                        {
                            inner.clone()
                        }
                        _ => args,
                    };
                    let thought_re = regex::Regex::new(r#"(?is)"thought"\s*:\s*"(.*?)"\s*(?:,|\})"#).ok();
                    let thought_raw = thought_re
                        .as_ref()
                        .and_then(|re| re.captures(json_str))
                        .and_then(|c| c.get(1))
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default();
                    return ToolCallParse::Call {
                        tool,
                        arguments: args,
                        thought: decode_json_escapes(&thought_raw),
                    };
                }
                _ if has_name && !has_tool_key => return ToolCallParse::None,
                _ => {
                    // Тул опознан, но arguments потеряны — правдивое состояние
                    // вместо тихой диспетчеризации Value::Null.
                    let diagnostic = match scan {
                        ArgsScan::Truncated => format!(
                            "поле `arguments` оборвано: объект {{...}} не закрыт до конца ответа (обрыв по лимиту токенов, текст конверта ~{} символов)",
                            json_str.chars().count()
                        ),
                        ArgsScan::Invalid { offset } => format!(
                            "поле `arguments` — невалидный JSON около позиции {}: \"{}\"",
                            offset,
                            fragment_around(json_str, offset)
                        ),
                        _ => "в конверте не найдено поле `arguments` с объектом {...}".to_string(),
                    };
                    let thought_re = regex::Regex::new(r#"(?is)"thought"\s*:\s*"(.*?)"\s*(?:,|\})"#).ok();
                    let thought_raw = thought_re
                        .as_ref()
                        .and_then(|re| re.captures(json_str))
                        .and_then(|c| c.get(1))
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default();
                    return ToolCallParse::ArgsLost {
                        tool,
                        thought: decode_json_escapes(&thought_raw),
                        diagnostic,
                    };
                }
            }
        }
    }
    ToolCallParse::None
}

/// AntML/vendor XML-диалект tool call'ов (`<invoke name="...">` + `<parameter>`),
/// привычный для части сторонних облачных моделей (инцидент 09.11.2026: dots
/// оборачивал emit_signal в `<dots_function_call><invoke name="emit_signal">…`).
/// `parse_tool_call_from_json` этот диалект не понимает, а `extract_json_block`
/// на таком ответе хватал вложенный value-JSON параметра (фиктивные
/// «несуществующие сабагенты» через target-коллизию). Содержимое parameter
/// трактуем как JSON (object/array/number/bool/null), иначе — сырая строка.
/// Возвращается ПЕРВЫЙ invoke в тексте (та же семантика «первого конверта»,
/// что у JSON-пути).
fn parse_tool_call_from_xml_invoke(text: &str) -> ToolCallParse {
    let invoke_re =
        regex::Regex::new(r#"(?is)<invoke\s+name\s*=\s*"([^"]+)"\s*>(.*?)</invoke"#).ok();
    let param_re =
        regex::Regex::new(r#"(?is)<parameter\s+name\s*=\s*"([^"]+)"\s*>(.*?)</parameter"#).ok();
    let (Some(invoke_re), Some(param_re)) = (invoke_re, param_re) else {
        return ToolCallParse::None;
    };
    let Some(caps) = invoke_re.captures(text) else {
        return ToolCallParse::None;
    };
    let tool = caps[1].trim().to_string();
    if !is_valid_tool_name(&tool) {
        return ToolCallParse::None;
    }
    let body = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
    let mut arguments = serde_json::Map::new();
    for p in param_re.captures_iter(body) {
        let pname = p[1].trim().to_string();
        let raw = p[2].trim();
        let value = parse_json_tolerant_block(raw)
            .unwrap_or_else(|| serde_json::Value::String(raw.to_string()));
        arguments.insert(pname, value);
    }
    let arguments = if arguments.is_empty() {
        // invoke без параметров ≈ легаси-конверт {"tool": ...} без arguments —
        // диспетчеризация с Null-аргументами (семантика parse_tool_call_from_json).
        serde_json::Value::Null
    } else {
        serde_json::Value::Object(arguments)
    };
    ToolCallParse::Call {
        tool,
        arguments,
        thought: String::new(),
    }
}

pub fn parse_tool_call_detailed(text: &str) -> ToolCallParse {
    // XML-диалект проверяем ДО JSON-конверта: ответ dots-класса содержит и
    // вложенный value-JSON, extract_json_block схватил бы его и вернул None,
    // не дойдя до invoke. JSON-конверт с <invoke> внутри строки — редкий
    // вырожденный случай, им жертвуем в пользу работающего диалекта.
    let xml = parse_tool_call_from_xml_invoke(text);
    if !matches!(xml, ToolCallParse::None) {
        return xml;
    }
    if let Some(json_str) = extract_json_block(text) {
        return parse_tool_call_from_json(&json_str);
    }
    ToolCallParse::None
}

pub fn parse_tool_call(text: &str) -> Option<(String, serde_json::Value, String)> {
    match parse_tool_call_detailed(text) {
        ToolCallParse::Call {
            tool,
            arguments,
            thought,
        } => Some((tool, arguments, thought)),
        _ => None,
    }
}

pub fn strip_tool_call(text: &str) -> (String, Option<(String, serde_json::Value, String)>) {
    if let Some(json_str) = extract_json_block(text) {
        if let ToolCallParse::Call {
            tool,
            arguments,
            thought,
        } = parse_tool_call_from_json(&json_str)
        {
            let cleaned = remove_fenced_json_blocks(text);
            // Если весь вывод модели — JSON-конверт инструмента (без окружающего
            // свободного текста), анализом считаем пустость. Свободный текст агента в
            // этом случае живёт в поле `thought` конверта, и оркестратор (dispatch.rs)
            // корректно подхватит его как `final_response`. Это чинит баг, когда
            // сигнальный агент под грамматикой контракта отдавал голый конверт вместо
            // аналитического отчёта (см. docs/SIGNAL_CONTRACTS.md: свободный текст в
            // поле `thought`, грамматику отключать запрещено).
            let cleaned_trim = cleaned.trim();
            let analysis = if cleaned_trim.is_empty() || cleaned_trim == json_str.trim() {
                String::new()
            } else {
                cleaned
            };
            return (analysis, Some((tool, arguments, thought)));
        }
    }
    // XML-диалект (AntML/vendor, 09.11.2026): invoke-блок тоже вырезаем из
    // видимого отчёта — иначе разметка <dots_function_call><invoke>… утекает
    // в анализ (dispatch.rs строит отчёт агента этой функцией).
    if let ToolCallParse::Call { tool, arguments, thought } = parse_tool_call_from_xml_invoke(text) {
        let cleaned = remove_invoke_xml_blocks(text);
        let analysis = if cleaned.trim().is_empty() {
            String::new()
        } else {
            cleaned
        };
        return (analysis, Some((tool, arguments, thought)));
    }
    (text.to_string(), None)
}

fn remove_invoke_xml_blocks(text: &str) -> String {
    let mut cleaned = text.to_string();
    // Vendor-обёртка вида <dots_function_call><invoke …>…</invoke></dots_function_call>.
    if let Ok(re) = regex::Regex::new(r"(?is)<[\w-]*function_call>\s*<invoke\b.*?</invoke>\s*</[\w-]*function_call>") {
        cleaned = re.replace_all(&cleaned, "").to_string();
    }
    // Голый invoke без vendor-обёртки.
    if let Ok(re) = regex::Regex::new(r"(?is)<invoke\b.*?</invoke>") {
        cleaned = re.replace_all(&cleaned, "").to_string();
    }
    cleaned.trim().to_string()
}

fn remove_fenced_json_blocks(text: &str) -> String {
    if let Ok(re) = regex::Regex::new(r"(?s)```json\s*.*?```") {
        re.replace_all(text, "").to_string().trim().to_string()
    } else {
        text.to_string()
    }
}

pub fn parse_orchestrator_response(text: &str) -> Option<ParsedOrchestratorResponse> {
    if let Some(json_str) = extract_json_block(text) {
        let parsed = serde_json::from_str::<serde_json::Value>(&json_str)
            .or_else(|_| serde_json::from_str(&json_str.replace('\n', " ").replace('\r', "")));
        if let Ok(val) = parsed {
            if val.get("target").is_some() {
                let target = val.get("target").and_then(|v| v.as_str()).unwrap_or("user").to_string();
                let content = val.get("task_or_response").or_else(|| val.get("response"))
                    .or_else(|| val.get("task")).or_else(|| val.get("message")).or_else(|| val.get("content"))
                    .and_then(|v| v.as_str()).unwrap_or("").to_string();
                let thought = val.get("thought").and_then(|v| v.as_str()).unwrap_or("").to_string();
                return Some(ParsedOrchestratorResponse { target, content, thought });
            }
        } else {
            let target_re = regex::Regex::new(r#"(?is)"target"\s*:\s*"([^"]+)""#).ok()?;
            if let Some(target_cap) = target_re.captures(&json_str) {
                let target = target_cap.get(1)?.as_str().to_string();
                let task_re = regex::Regex::new(r#"(?s)"task_or_response"\s*:\s*"(.*)"\s*(?:\}|,)"#).ok()?;
                let content_raw = task_re.captures(&json_str).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()).unwrap_or_default();
                let content = decode_json_escapes(&content_raw);
                let thought_re = regex::Regex::new(r#"(?is)"thought"\s*:\s*"(.*?)"\s*(?:,|\})"#).ok()?;
                let thought_raw = thought_re.captures(&json_str).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()).unwrap_or_default();
                let thought = decode_json_escapes(&thought_raw);
                return Some(ParsedOrchestratorResponse { target, content, thought });
            }
        }
    }
    None
}

pub fn has_incomplete_json_action(text: &str) -> bool {
    if let Some(json_str) = extract_json_block(text) {
        let parsed = serde_json::from_str::<serde_json::Value>(&json_str)
            .or_else(|_| serde_json::from_str(&json_str.replace('\n', " ").replace('\r', "")));
        if let Ok(val) = parsed {
            let has_thought = val.get("thought").is_some();
            let has_target = val.get("target").is_some();
            let has_tool = val.get("tool").is_some();
            return has_thought && !has_target && !has_tool;
        }
    }
    false
}

/// Эвристика: текст похож на попытку tool-call конверта (есть `"name"`/`"tool"`
/// + ключ аргументов), но JSON-блок не парсится — модель выдала сломанный
/// конверт (неэкранированные кавычки в content, незакрытые скобки и т.п.).
/// Валидные tool-call'ы сюда не попадают (их распознаёт `parse_tool_call` выше),
/// как и посторонние JSON-отчёты (валидный JSON парсится). Охватывает и native
/// (`arguments`), и legacy (плоские `path`/`content`/`command`) конверты.
pub fn looks_like_broken_tool_call(text: &str) -> bool {
    let t = text.to_lowercase();
    // native-конверт: {"name": ..., "arguments": {...}} — arguments обязателен.
    let native = t.contains("\"name\"")
        && (t.contains("\"arguments\"") || t.contains("\"arg\""));
    // legacy-конверт: {"tool": ..., path/content/command...} — плоские аргументы.
    let legacy = t.contains("\"tool\"")
        && (t.contains("\"arguments\"")
            || t.contains("\"path\"")
            || t.contains("\"content\"")
            || t.contains("\"command\""));
    if !(native || legacy) {
        return false;
    }
    !is_valid_json_action(text)
}

fn decode_json_escapes(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\\"", "\"").replace("\\t", "\t").replace("\\\\", "\\")
}

// ─── Разделение размышлений и ответа (thinking mode) ───
//
// Поддерживаем два формата «мышления вслух», которые модели используют до ответа:
//  1. Gemma4-каналы:   `<|channel>thought\n...<channel|>\n<|channel>response\n...`
//  2. Qwen/R1/Bonsai thinking-режим: маркер `思考`/`thinking` ... закрытие ` 响应`/` response`
//     (блок может быть незакрытым — генерация оборвалась лимитом токенов).

/// Контент Gemma4-канала `<|channel>KIND ... <channel|>` (или незакрытого).
fn extract_gemma_channel(raw: &str, kind: &str) -> Option<String> {
    let mut search = 0usize;
    while let Some(rel) = raw[search..].find("<|channel>") {
        let abs = search + rel;
        let after_open = &raw[abs + "<|channel>".len()..];
        let kind_end = after_open.find(['\n', '<']).unwrap_or(after_open.len());
        if after_open[..kind_end].trim() == kind {
            let content = &after_open[kind_end..];
            let end = content
                .find("<channel|>")
                .or_else(|| content.find("</|channel>"))
                .unwrap_or(content.len());
            let c = content[..end].trim().to_string();
            if !c.is_empty() {
                return Some(c);
            }
        }
        search = abs + "<|channel>".len();
    }
    None
}

/// Разделяет сырой ответ LLM на (размышления, финальный ответ).
/// Если маркеры размышлений не распознаны — всё считается ответом.
pub fn split_thinking_and_answer(raw: &str) -> (String, String) {
    if raw.contains("<|channel>") {
        let thinking = extract_gemma_channel(raw, "thought")
            .or_else(|| extract_gemma_channel(raw, "thinking"));
        let answer = extract_gemma_channel(raw, "response")
            .or_else(|| extract_gemma_channel(raw, "content"));
        if thinking.is_some() || answer.is_some() {
            return (thinking.unwrap_or_default(), answer.unwrap_or_default());
        }
    }

    // Самозакрывающийся `<think/>` — размышлений нет, всё после — ответ
    if let Some(pos) = raw.find("<think/>").or_else(|| raw.find("<think />")) {
        let after = raw[pos..].find('>').map(|i| pos + i + 1).unwrap_or(raw.len());
        return (String::new(), raw[after..].trim().to_string());
    }

    // `<think>...</think>` теги (или незакрытый `<think>` в конце генерации)
    if let Some(start) = raw.find("<think") {
        let after_tag = raw[start..]
            .find('>')
            .map(|i| start + i + 1)
            .unwrap_or(start + "<think>".len());
        if let Some(close_rel) = raw[after_tag..].find("</think") {
            let close_start = after_tag + close_rel;
            let close_end = raw[close_start..]
                .find('>')
                .map(|i| close_start + i + 1)
                .unwrap_or(raw.len());
            return (
                raw[after_tag..close_start].trim().to_string(),
                raw[close_end..].trim().to_string(),
            );
        }
        return (raw[after_tag..].trim().to_string(), String::new());
    }

    // Qwen/R1 thinking-режим: ответ начинается с маркера размышлений.
    // Закрывающий маркер опционален (модель могла оборваться в середине).
    const OPEN_ZH: &str = "\u{601d}\u{8003}"; // 思考
    const OPEN_EN: &str = "thinking";
    const CLOSE_ZH: &str = "\u{54cd}\u{5e94}"; // 响应
    const CLOSE_EN: &str = "response";

    let trimmed = raw.trim_start();
    let body_start = if trimmed.starts_with(OPEN_ZH) {
        OPEN_ZH.len()
    } else if trimmed.starts_with(OPEN_EN) {
        OPEN_EN.len()
    } else {
        return (String::new(), raw.to_string());
    };

    // Позиция в исходном тексте сразу после открывающего маркера
    let full_start = raw.len() - trimmed.len() + body_start;
    let body = &raw[full_start..];

    let close_zh = body.find(CLOSE_ZH);
    let close_en = body.find(CLOSE_EN);
    match (close_zh, close_en) {
        (Some(p), _) => {
            let thinking = body[..p].trim().to_string();
            let answer = body[p + CLOSE_ZH.len()..].trim().to_string();
            (thinking, answer)
        }
        (None, Some(p)) => {
            let thinking = body[..p].trim().to_string();
            let answer = body[p + CLOSE_EN.len()..].trim().to_string();
            (thinking, answer)
        }
        (None, None) => (body.trim().to_string(), String::new()),
    }
}

/// True, если генерация оборвалась ВНУТРИ размышлений и финального ответа ещё нет.
/// Используется, чтобы продолжить генерацию с места обрыва, а не генерировать ЗАНОВО.
pub fn is_thinking_truncated(raw: &str) -> bool {
    if raw.trim().is_empty() {
        return false;
    }
    let (thinking, answer) = split_thinking_and_answer(raw);
    if !thinking.trim().is_empty() && answer.trim().is_empty() {
        return true;
    }
    // Незакрытый `<think ...>`: открывающий тег есть, закрывающего нет.
    // Никаких эвристик по подстроке " thought" — обычное английское слово в
    // черновике не должно отключать детект обрыва. Самозакрывающийся
    // `<think/>` думателем не является.
    if let Some(pos) = raw.find("<think") {
        let rest = raw[pos + "<think".len()..].trim_start();
        if !rest.starts_with("/>") && !raw.contains("</think") {
            return true;
        }
    }
    // Родной канал Gemma: `<|channel>thought` без закрытия канала.
    if raw.contains("<|channel>thought")
        && !raw.contains("<channel|>")
        && !raw.contains("</|channel>")
    {
        return true;
    }
    false
}

/// Нужна ли «докачка» оборванной генерации: размышления не завершены или JSON
/// незакрыт, а причина остановки — обрыв, а не патология (зацикливание) или
/// отмена пользователем. Решение принимается по СОДЕРЖИМОМУ ответа (незакрытый
/// думатель или неполный JSON-конверт), а не по stop_reason.
/// LOOP_DETECTED/CANCELLED докачку не запускают.
pub fn needs_cutoff_continuation(raw: &str, stop_reason: &str) -> bool {
    if matches!(stop_reason, "CANCELLED" | "LOOP_DETECTED") {
        return false;
    }
    if is_thinking_truncated(raw) {
        return true;
    }
    // Проверка незакрытого JSON: ответ содержит `{` (начало JSON-конверта),
    // но parse_tool_call не смог извлечь валидный tool call — значит JSON обрезан.
    if raw.contains('{') && !is_valid_json_action(raw) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// План v3 (слой 3): тул опознан, но arguments не читаются — состояние
    /// ArgsLost возвращается с диагностикой, тул НЕ вызывается с Value::Null.
    /// Регресс прогона 04.11.2026 01:33–01:40 (excel_apply ×2 с args=null).
    #[test]
    fn args_lost_yields_diagnostic_not_null_call() {
        // Невалидный JSON внутри arguments (комментарий — как в реальном прогоне).
        let broken = "Продолжаю заполнение данных.\n\n```json\n{\n  \"thought\": \"Завершаю таблицу\",\n  \"tool\": \"excel_apply\",\n  \"arguments\": {\n    \"ops\": [\n      {\"type\": \"set_rows\", \"sheet\": \"Продажи\", \"rows\": [[1, 2]]} // пример расчета\n    ]\n  }\n}\n```";
        match parse_tool_call_detailed(broken) {
            ToolCallParse::ArgsLost { tool, diagnostic, .. } => {
                assert_eq!(tool, "excel_apply");
                assert!(
                    diagnostic.contains("невалидный JSON") && diagnostic.contains("позиции"),
                    "диагностика обязана называть позицию ошибки, получили: {diagnostic}"
                );
            }
            other => panic!("ожидался ArgsLost, получен: {other:?}"),
        }
        // Обёртка (старый контракт) возвращает None — тул с null не вызовется.
        assert!(parse_tool_call(broken).is_none(), "ArgsLost не должен проходить как Call(null)");
    }

    #[test]
    fn args_truncated_reported_as_truncated() {
        // Обрыв внутри arguments (MAX_TOKENS): объект не закрыт.
        let truncated = "```json\n{\n  \"tool\": \"excel_apply\",\n  \"arguments\": {\n    \"ops\": [\n      {\"type\": \"set_rows\", \"rows\": [[1, 2],";
        match parse_tool_call_detailed(truncated) {
            ToolCallParse::ArgsLost { tool, diagnostic, .. } => {
                assert_eq!(tool, "excel_apply");
                assert!(diagnostic.contains("оборвано"), "ожидали диагноз обрыва, получили: {diagnostic}");
            }
            other => panic!("ожидался ArgsLost (Truncated), получен: {other:?}"),
        }
    }

    #[test]
    fn valid_legacy_envelope_still_parses_as_call() {
        let ok = "{\"thought\": \"делаю\", \"tool\": \"excel_apply\", \"arguments\": {\"ops\": [{\"type\": \"set_rows\"}]}}";
        match parse_tool_call_detailed(ok) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "excel_apply");
                assert!(arguments["ops"].is_array());
            }
            other => panic!("валидный конверт обязан парситься как Call, получен: {other:?}"),
        }
        // Целый блок невалиден (мусор-объект из прозы перед конвертом — tolerant
        // падает), но depth-сканнер находит сбалансированный валидный конверт
        // вторым кандидатом и спасает tool+arguments.
        let rescued = "```json\n{пример из прозы} {\"thought\": \"делаю\", \"tool\": \"excel_apply\", \"arguments\": {\"ops\": [{\"type\": \"set_rows\", \"rows\": [[\"а\", \"б\"]]}]}}\n```";
        match parse_tool_call_detailed(rescued) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "excel_apply");
                assert_eq!(arguments["ops"][0]["type"], "set_rows");
            }
            other => panic!("depth-сканнер обязан спасти arguments, получен: {other:?}"),
        }
    }

    /// Механический признак «обрыв внутри ```json-конверта» (баг №3, лог 01.11.26):
    /// пунктуационная эвристика пропускала обрывок конверта, кончающийся кавычкой.
    #[test]
    fn unclosed_json_fence_detected_on_log_case() {
        // Точный кейс из лога: «Конечно! … ```json { "»
        let from_log = "Конечно! Сейчас сделаю клип.\n\n```json\n{\n  \"tool\": \"generate_video\",\n  \"arguments\": {\n    \"";
        assert!(has_unclosed_json_fence(from_log), "обрыв внутри открытого конверта обязан детектироваться");

        // Ранняя обрезка: конверт только открылся
        assert!(has_unclosed_json_fence("текст\n```json\n{ \""));
        // Пустой конверт без тела
        assert!(has_unclosed_json_fence("текст ```json"));

        // Закрытый конверт — не обрыв
        assert!(!has_unclosed_json_fence("текст\n```json\n{\"tool\":\"x\"}\n```\nготово."));
        // Оградки нет вовсе — не обрыв
        assert!(!has_unclosed_json_fence("обычный финальный ответ."));
        // Незакрытая ОБОЗНАЧАЮЩАЯ оградка обычного кода — не json-конверт
        assert!(!has_unclosed_json_fence("код:\n```rust\nfn main() {}"));
    }

    /// Строгая JSON-полнота для гейта докачки: «валидно» = вся структурная
    /// единица завершена, а не «где-то в тексте есть парсабельный JSON»
    /// (граница №1 ревью специалиста 14.11.2026).
    #[test]
    fn is_complete_json_response_strictness() {
        // Голый JSON целиком — валидно.
        assert!(is_complete_json_response("{\"tool\":\"x\",\"arguments\":{}}"));
        // Закрытый фенс — валидно (даже с прозой вокруг).
        assert!(is_complete_json_response("мысль\n```json\n{\"tool\":\"x\"}\n```"));
        // Обрыв посреди конверта — НЕ валидно (докачка обязательна).
        assert!(!is_complete_json_response("```json\n{\"tool\":\"x\", \"arg\": \"знач"));
        // Случайный {...} в прозе обрезанного ответа НЕ закрывает докачку:
        // рыхлая is_valid_json_action здесь возвращала true.
        assert!(!is_complete_json_response(
            "Пункт 1. Правило {\"x\": 1} упомянуто. Пункт 2 оборван посередине сло"
        ));
        // Пустой и проза — не JSON.
        assert!(!is_complete_json_response(""));
        assert!(!is_complete_json_response("обычный финальный ответ."));
    }

    #[test]
    fn cutoff_continuation_unclosed_think_any_stop() {
        let raw = "<think\nразмышления оборваны";
        assert!(needs_cutoff_continuation(raw, "STOP_WORD"));
        assert!(needs_cutoff_continuation(raw, "MAX_TOKENS"));
        assert!(needs_cutoff_continuation(raw, "EOS"));
    }

    /// Q1 спеца: обычное английское слово "thought" в черновике больше не
    /// отключает детект обрыва (эвристика по подстроке удалена).
    #[test]
    fn unclosed_think_with_english_word_thought_is_truncated() {
        let raw = "<|channel>response\nОтвет\n<think\nI thought about it";
        assert!(is_thinking_truncated(raw));
        assert!(needs_cutoff_continuation(raw, "MAX_TOKENS"));
        // Самозакрывающийся `<think/>` — не думатель, обрыва нет.
        assert!(!is_thinking_truncated("<think/> I thought about it"));
    }

    #[test]
    fn cutoff_continuation_closed_think_no_answer() {
        let raw = " 思考\nмысли без ответа\n 响应";
        assert!(needs_cutoff_continuation(raw, "STOP_WORD"));
    }

    #[test]
    fn cutoff_continuation_plain_and_empty() {
        assert!(!needs_cutoff_continuation("", "STOP_WORD"));
        assert!(!needs_cutoff_continuation("обычный ответ.", "STOP_WORD"));
        assert!(!needs_cutoff_continuation("<|channel>response\nответ", "STOP_WORD"));
        assert!(!needs_cutoff_continuation(" 思考\nмысли\n 响应\nИтоговый ответ.", "MAX_TOKENS"));
    }

    #[test]
    fn cutoff_continuation_not_for_pathology() {
        let raw = "<think\nразмышления";
        assert!(!needs_cutoff_continuation(raw, "LOOP_DETECTED"));
        assert!(!needs_cutoff_continuation(raw, "CANCELLED"));
    }

    #[test]
    fn split_qwen_thinking_closed() {
        let raw = " 思考\nПроанализирую задачу.\n 响应\nИтоговый ответ.";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(t, "Проанализирую задачу.");
        assert_eq!(a, "Итоговый ответ.");
    }

    #[test]
    fn split_qwen_thinking_english_markers() {
        let raw = " thinking\nSome reasoning here.\n response\nFinal answer.";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(t, "Some reasoning here.");
        assert_eq!(a, "Final answer.");
    }

    #[test]
    fn split_qwen_thinking_truncated() {
        let raw = " 思考\nРазмышления оборваны в середине предложе";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(a, "");
        assert!(!t.is_empty());
        assert!(is_thinking_truncated(raw));
    }

    #[test]
    fn split_plain_text_is_answer() {
        let raw = "Обычный ответ без размышлений.";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(t, "");
        assert_eq!(a, raw);
        assert!(!is_thinking_truncated(raw));
    }

    #[test]
    fn split_gemma4_channels() {
        let raw = "<|channel>thought\nвнутренние размышления<channel|>\n<|channel>response\nфинальный ответ";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(t, "внутренние размышления");
        assert_eq!(a, "финальный ответ");
    }

    #[test]
    fn split_gemma4_thought_only() {
        let raw = "<|channel>thought\nмысли без ответа";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(t, "мысли без ответа");
        assert_eq!(a, "");
        assert!(is_thinking_truncated(raw));
    }

    #[test]
    fn split_think_tag_closed() {
        let raw = "<think>размышления</think>\nОтвет после тега.";
        let (t, a) = split_thinking_and_answer(raw);
        assert_eq!(t, "размышления");
        assert_eq!(a, "Ответ после тега.");
    }

    #[test]
    fn is_agent_error_detects_prefix() {
        assert!(crate::domain::orchestrator::is_agent_error("⚠️ ОШИБКА_АГЕНТА: Агент 'x' не смог"));
        assert!(!crate::domain::orchestrator::is_agent_error("нормальный ответ агента"));
        assert!(!crate::domain::orchestrator::is_agent_error(""));
    }

    #[test]
    fn extract_json_prefers_last_valid_over_garbage_prefix() {
        // Мусорная {…} из прозы/размышлений в начале + реальный JSON в конце:
        // раньше first-{ … last-} склеивал оба и парсинг падал (баг emit_signal).
        let text = "thinking\nРазмышления {в фигурных скобках без смысла} и текст\n\
            {\"arguments\": {\"key\": \"soma_translator\", \"value\": \"РУКОСТЬ ИЗВЕСТНА\"}, \"tool\": \"emit_signal\"}";
        let blk = extract_json_block(text).expect("должен найти валидный JSON в конце");
        let val: serde_json::Value = serde_json::from_str(&blk).expect("найденный блок — валидный JSON");
        assert_eq!(val["tool"], "emit_signal");
        assert_eq!(val["arguments"]["key"], "soma_translator");
    }

    #[test]
    fn extract_json_handles_nested_braces_and_quotes() {
        // Скобки внутри JSON-строк и вложенные объекты должны учитываться.
        let text = "перед {\"a\": \"текст {скобка} внутри\", \"nested\": {\"b\": [1, 2]}} после";
        let blk = extract_json_block(text).expect("должен извлечь полный объект");
        let val: serde_json::Value = serde_json::from_str(&blk).expect("валидный JSON");
        assert_eq!(val["nested"]["b"][1], 2);
    }

    #[test]
    fn parse_tool_call_from_emit_signal_envelope() {
        let parsed = parse_tool_call("{\"arguments\": {\"key\": \"soma_translator\", \"value\": \"РУКОСТЬ ИЗВЕСТНА\"}, \"tool\": \"emit_signal\"}")
            .expect("конверт emit_signal распознаётся");
        assert_eq!(parsed.0, "emit_signal");
        assert_eq!(parsed.1["key"], "soma_translator");
    }

    #[test]
    fn parse_tool_call_accepts_native_openai_name_envelope() {
        // Нативный OpenAI-конверт (формат tools[] llama.cpp): модель зовёт тул
        // через {"name": ..., "arguments": {...}} вместо легаси {"tool": ...}.
        let parsed = parse_tool_call(
            "```json\n{\"name\": \"read_file\", \"arguments\": {\"path\": \".agents_workspace/test_task/session_store.py\"}}\n```",
        )
        .expect("конверт с name распознаётся");
        assert_eq!(parsed.0, "read_file");
        assert_eq!(parsed.1["path"], ".agents_workspace/test_task/session_store.py");
    }

    #[test]
    fn parse_tool_call_rejects_native_envelope_without_arguments() {
        // {"name": ...} без arguments/arg — это не tool call, а посторонний JSON
        // с ключом name (например, финальный отчёт) — ложное срабатывание нельзя.
        assert!(parse_tool_call("{\"name\": \"read_file\"}").is_none());
        assert!(parse_tool_call("```json\n{\"name\": \"Вердикт\", \"result\": \"ok\"}\n```").is_none());
        assert!(parse_tool_call("{\"name\": \"emit_signal\"}").is_none());
    }

    #[test]
    fn parse_tool_call_legacy_tool_key_still_works_without_arguments() {
        // Легаси-конверт {"tool": ...} без аргументов остаётся распознаваемым
        // (flattened emit_signal и пр.) — регрессии не должно быть.
        let parsed = parse_tool_call("{\"tool\": \"emit_signal\"}").expect("легаси конверт работает");
        assert_eq!(parsed.0, "emit_signal");
    }

    #[test]
    fn parse_tool_call_accepts_literal_newlines_in_content() {
        // qwen3.8 (llama.cpp) эмитит content МНОГОСТРОЧНЫМ raw-текстом: кавычки
        // экранирует корректно (`\"\"\"`), но живые переводы строк внутри строки
        // НЕ экранирует (Rust serde_json их отвергает). Пре-пасс должен заменить
        // их на `\n`-последовательности, сохранив контент (не сплющивая в пробелы).
        let content = "\\\"\\\"\\\"Хранилище сессий.\n\nclass SessionStore:\n    _sessions: dict = {}\n    def get(self):\n        return {}";
        let raw = format!("```json\n{{\"name\": \"write_file\", \"arguments\": {{\"path\": \"a.py\", \"content\": \"{}\"}}}}\n```", content);
        let parsed = parse_tool_call(&raw).expect("конверт с живыми переводами строк парсится");
        assert_eq!(parsed.0, "write_file");
        let c = parsed.1["content"].as_str().expect("content — строка");
        assert!(c.contains("class SessionStore:"), "content сохраняет переводы строк: {}", c);
        assert!(c.contains('\n'));
    }

    #[test]
    fn parse_tool_call_accepts_braces_inside_content() {
        // Фигурные скобки внутри content (f-строки Python `{eu.total()}`) не должны
        // обрезать arguments — обработку ведёт depth-aware сканнер, не `{.*?}`.
        let content = "assert eu.total() == 1, f\"eu видит {eu.total()}\"";
        let raw = format!("```json\n{{\"name\": \"write_file\", \"arguments\": {{\"path\": \"a.py\", \"content\": \"{}\"}}}}\n```", content.replace('"', "\\\""));
        let parsed = parse_tool_call(&raw).expect("конверт со скобками в content парсится");
        assert_eq!(parsed.1["path"], "a.py");
        assert!(parsed.1["content"].as_str().unwrap().contains("eu.total()"));
    }

    #[test]
    fn parse_tool_call_null_args_is_not_valid_call() {
        // Если аргументы распознать не удалось (сломанный JSON: незакрытая строка,
        // битые кавычки внутри content) — НЕ вызывать тул с null-аргументами
        // (это бы привело к «параметр path обязателен» ×3 → стоп). Парсер
        // возвращает None, и оркестратор пойдёт по пути отложенной ошибки.
        let raw = r#"{"name": "write_file", "arguments": {"path": "a.py", "content": "abc "def" ghi"}}"#;
        assert!(parse_tool_call(raw).is_none());
        let raw = r#"{"tool": "write_file", "path": "a.py", "content": "abc "def" ghi"}"#;
        assert!(parse_tool_call(raw).is_none());
        // Валидный конверт (даже с фигурными скобками и переносами в content)
        // эвристика «сломанного конверта» не должна помечать.
        let content = "f\"eu сумма {eu.total()}\"";
        let raw = format!("```json\n{{\"name\": \"write_file\", \"arguments\": {{\"path\": \"a.py\", \"content\": \"{}\"}}}}\n```", content.replace('"', "\\\""));
        assert!(!looks_like_broken_tool_call(&raw));
    }

    #[test]
    fn looks_like_broken_tool_call_heuristic() {
        // Неэкранированная кавычка внутри content ломает JSON: parse_tool_call
        // даст None, но эвристика обязана опознать «попытку tool-call» — по ней
        // оркестратор вернёт модели фидбек вместо «параметр path обязателен».
        let broken = r#"{"name": "write_file", "arguments": {"path": "a.py", "content": "if x == "y": pass"}}"#;
        assert!(looks_like_broken_tool_call(broken));
        let broken_legacy = r#"{"tool": "write_file", "path": "a.py", "content": " если " тут"}"#;
        assert!(looks_like_broken_tool_call(broken_legacy));
        // Чистая проза и валидный конверт без arguments — НЕ «сломанный вызов».
        assert!(!looks_like_broken_tool_call("Пробую вызвать write_file, но код не готов."));
        assert!(!looks_like_broken_tool_call("{\"name\": \"write_file\", \"arguments\": {\"path\": \"b.py\", \"content\": \"print(1)\"}}"));
    }

    #[test]
    fn parse_tool_call_accepts_flattened_emit_signal_envelope() {
        // qwen3.8 (и слабые модели) эмитят конверт БЕЗ обёртки arguments:
        // {"tool":"emit_signal","key":..,"value":..}. Парсер должен нормализовать.
        let parsed = parse_tool_call("{\"tool\": \"emit_signal\", \"key\": \"soma_translator\", \"value\": {\"handness\": \"левша\"}}")
            .expect("сплющенный конверт emit_signal распознаётся");
        assert_eq!(parsed.0, "emit_signal");
        assert_eq!(parsed.1["key"], "soma_translator");
        assert_eq!(parsed.1["value"]["handness"], "левша");
    }

    #[test]
    fn extract_json_returns_none_without_valid_json() {
        assert!(extract_json_block("просто текст {без json}").is_none());
        assert!(extract_json_block("{broken \"key\": }").is_none());
    }

    #[test]
    fn extract_json_fenced_preferred() {
        let text = "слова\n```json\n{\"tool\": \"write\", \"arguments\": {}}\n```\nконец {мусор}";
        let blk = extract_json_block(text).expect("fenced-блок приоритетнее");
        assert!(blk.contains("\"tool\""));
    }

    #[test]
    fn parse_tool_call_recognizes_vendor_xml_invoke_dialect() {
        // dots (09.11.2026): сторонние модели оборачивают tool call в свой
        // XML-диалект <dots_function_call><invoke name=...>. JSON-путь на таком
        // ответе хватал вложенный value-JSON (с полем target) и возвращал None —
        // вызов терялся, value уходил в легаси-маршрутизацию.
        let raw = "<think>нужно передать вердикт</think>\n\
                   <dots_function_call>\n\
                   <invoke name=\"emit_signal\">\n\
                   <parameter name=\"key\">validator_report</parameter>\n\
                   <parameter name=\"value\">\n\
                   {\"e1\": \"Ступор перед вкладками\", \"target\": \"Тупик при анализе вкладок браузера\"}\n\
                   </parameter>\n\
                   </invoke>\n\
                   </dots_function_call>";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "emit_signal");
                assert_eq!(arguments["key"], "validator_report");
                // value-JSON с top-level `target` распознан как ОБЪЕКТ value,
                // а не как легаси-маршрутизация (target-коллизия, §00.2):
                assert_eq!(arguments["value"]["target"], "Тупик при анализе вкладок браузера");
                assert_eq!(arguments["value"]["e1"], "Ступор перед вкладками");
            }
            other => panic!("XML-диалект обязан распознаваться как Call: {:?}", other),
        }
    }

    #[test]
    fn parse_tool_call_xml_invoke_plain_and_scalar_params() {
        // Голый invoke без vendor-обёртки + скаляры: JSON-массив, число, сырая строка.
        let raw = "<invoke name=\"excel_apply\">\n\
                   <parameter name=\"ops\">[{\"op\": \"read\"}, 2]</parameter>\n\
                   <parameter name=\"count\">7</parameter>\n\
                   <parameter name=\"note\">просто текст без JSON</parameter>\n\
                   </invoke>";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "excel_apply");
                assert_eq!(arguments["ops"][1], 2);
                assert_eq!(arguments["count"], 7);
                assert_eq!(arguments["note"], "просто текст без JSON");
            }
            other => panic!("plain invoke обязан распознаваться: {:?}", other),
        }
    }

    #[test]
    fn parse_tool_call_xml_invoke_invalid_name_is_none() {
        // Валидация имени та же, что у JSON-конверта: routing-слова («reply» и
        // пр.) тулами не являются.
        assert!(matches!(
            parse_tool_call_detailed("<invoke name=\"reply\"><parameter name=\"x\">1</parameter></invoke>"),
            ToolCallParse::None
        ));
        assert!(matches!(
            parse_tool_call_detailed("обычная проза без invoke"),
            ToolCallParse::None
        ));
    }

    #[test]
    fn parse_tool_call_json_envelope_still_works_alongside_xml() {
        // JSON-конверт не сломан XML-приоритетом (в JSON-конверте invoke нет —
        // XML-парсер возвращает None, работает прежний путь).
        match parse_tool_call_detailed(
            "{\"tool\": \"emit_signal\", \"arguments\": {\"key\": \"focus_keeper\", \"value\": \"Кластер\"}}",
        ) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "emit_signal");
                assert_eq!(arguments["value"], "Кластер");
            }
            other => panic!("JSON-конверт обязан парситься как раньше: {:?}", other),
        }
    }

    #[test]
    fn strip_tool_call_removes_vendor_xml_invoke_block() {
        // Отчёт агента строится strip_tool_call (dispatch.rs): invoke-разметка
        // не должна утекать в видимый анализ.
        let raw = "Аналитический отчёт по элементам.\n\
                   <dots_function_call>\n\
                   <invoke name=\"emit_signal\">\n\
                   <parameter name=\"key\">validator_report</parameter>\n\
                   <parameter name=\"value\">{\"e1\": false}</parameter>\n\
                   </invoke>\n\
                   </dots_function_call>";
        let (analysis, call) = strip_tool_call(raw);
        assert_eq!(call.as_ref().map(|c| c.0.as_str()), Some("emit_signal"));
        assert_eq!(analysis, "Аналитический отчёт по элементам.");
        assert!(!analysis.contains("invoke"), "разметка не утекает в отчёт: {analysis}");
    }

    // ── Баг B (21.11.2026, инцидент Qwen3.8-9B 00:40–00:44): двухобъектный
    // конверт `{"thought":…}` + `{"tool":…}`. Раньше tolerant-парс целого блока
    // падал на двух склеенных объектах, фолбэк-сканнер хватал ПЕРВЫЙ объект
    // (мысль) как arguments → тул получал arguments={"thought":…} →
    // «prompt_en пуст» ×3 → abort. ──

    #[test]
    fn parse_tool_call_two_object_envelope_fenced() {
        let raw = "```json\n{\"thought\": \"Нарисую слона в костюме.\"}\n{\"tool\": \"generate_image\", \"arguments\": {\"prompt_en\": \"An elegant elephant in a white formal suit\"}}\n```";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::Call {
                tool,
                arguments,
                thought,
            } => {
                assert_eq!(tool, "generate_image");
                assert_eq!(
                    arguments["prompt_en"],
                    "An elegant elephant in a white formal suit"
                );
                assert_eq!(thought, "Нарисую слона в костюме.");
            }
            other => panic!("двухобъектный конверт обязан быть Call: {:?}", other),
        }
    }

    #[test]
    fn parse_tool_call_two_object_envelope_non_fenced() {
        // Не-fenced путь extract_json_block отдаёт последний валидный объект —
        // конверт; главное — arguments не подменяется thought-объектом.
        let raw = "{\"thought\": \"мысли перед вызовом\"}\n{\"tool\": \"generate_image\", \"arguments\": {\"prompt_en\": \"elephant\"}}";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "generate_image");
                assert_eq!(arguments["prompt_en"], "elephant");
            }
            other => panic!("двухобъектный конверт без фенса обязан быть Call: {:?}", other),
        }
    }

    #[test]
    fn parse_tool_call_two_object_tool_inside_thought_string() {
        // «tool» внутри СТРОКИ мысли конвертом не является — ключи смотрим
        // только на верхнем уровне разобранного объекта.
        let raw = "```json\n{\"thought\": \"сначала проверю {\\\"tool\\\": \\\"write_file\\\"} как текст\"}\n{\"tool\": \"generate_image\", \"arguments\": {\"prompt_en\": \"x\"}}\n```";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "generate_image");
                assert_eq!(arguments["prompt_en"], "x");
            }
            other => panic!("конверт после thought-строки с JSON обязан быть Call: {:?}", other),
        }
    }

    #[test]
    fn parse_tool_call_truncated_tail_after_thought_is_args_lost() {
        // Обрезанный второй объект (лимит токенов): честный ArgsLost с именем
        // тула из хвоста — НЕ Call с thought-объектом в arguments.
        let raw = "```json\n{\"thought\": \"мысли\"}\n{\"tool\": \"generate_image\", \"arguments\": {\"prompt_en\": \"An elegant eleph";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::ArgsLost { tool, .. } => assert_eq!(tool, "generate_image"),
            other => panic!("обрыв хвоста обязан быть ArgsLost, получено {:?}", other),
        }
    }

    #[test]
    fn parse_tool_call_two_object_native_name_without_arguments_is_none() {
        // Нативный {"name": …} без arguments среди двух объектов — не tool call
        // (тот же гард, что у однообъектного пути).
        let raw = "{\"thought\": \"мысли\"}\n{\"name\": \"read_file\"}";
        assert!(matches!(
            parse_tool_call_detailed(raw),
            ToolCallParse::None
        ));
    }

    #[test]
    fn parse_tool_call_two_object_legacy_without_arguments_gets_empty_args() {
        // Легаси {"tool": …} без arguments: arguments = {} (план Бага B) —
        // thought-объект диспетчеризации не подменяет.
        let raw = "```json\n{\"thought\": \"сигналю\"}\n{\"tool\": \"emit_signal\"}\n```";
        match parse_tool_call_detailed(raw) {
            ToolCallParse::Call { tool, arguments, .. } => {
                assert_eq!(tool, "emit_signal");
                assert!(
                    arguments.as_object().map(|o| o.is_empty()).unwrap_or(false),
                    "arguments обязан быть пустым объектом, получено: {arguments}"
                );
            }
            other => panic!("легаси-конверт двумя объектами обязан быть Call: {:?}", other),
        }
    }

    #[test]
    fn scan_arguments_object_skips_thought_only_object() {
        // Инвариант сканнера: объект-мысль НИКОГДА не возвращается как arguments.
        let text = "{\"thought\": \"мысли\"}\n{\"tool\": \"generate_image\", \"arguments\": {\"prompt_en\": \"x\"}}";
        let scan = scan_arguments_object(text);
        assert!(
            matches!(&scan, ArgsScan::Found(v) if v.get("tool").is_some()),
            "сканнер обязан взять конверт (объект с ключом tool), не мысль"
        );
    }

    #[test]
    fn scan_arguments_object_truncated_after_thought_is_truncated() {
        let text = "{\"thought\": \"мысли\"}\n{\"tool\": \"generate_image\", \"arguments\": {\"prompt_en\": \"An elegant eleph";
        assert!(
            matches!(scan_arguments_object(text), ArgsScan::Truncated),
            "обрыв после thought-объекта обязан быть Truncated"
        );
    }
}
