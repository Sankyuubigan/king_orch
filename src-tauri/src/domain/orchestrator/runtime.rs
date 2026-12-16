use std::path::PathBuf;

/// Встроенные инструменты (единый источник — SSOT). Подмешиваются в промпт
/// каждого агента при РЕАЛЬНОМ вызове и в worst-case оценку контекста.
/// Схемы туду-инструментов (`todo_write` / `todo_list`). Это ОБЫЧНЫЕ инструменты,
/// НЕ built-in: подключаются только опционально (папка агента `coder`/`research`
/// либо явный `tools: ["todo"]` в .md), чтобы не жрать токены и не путать агентов,
/// которым чек-лист не нужен. Состояние хранится в сессии (thought с автором
/// `todo::<agent_id>`) и переживает компакцию контекста (Слой 2.2).
pub fn todo_tool_schemas() -> Vec<(String, String, serde_json::Value)> {
    vec![
        (
            "_todo".to_string(),
            "todo_write".to_string(),
            serde_json::json!({
                "name": "todo_write",
                "description": "Управление чек-листом задач агента. Используй для многошаговых задач, чтобы не терять план (он переживает сжатие контекста). Действия: add (нужен title), done/remove (по index или title), clear (очистить), list (показать).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["add", "done", "remove", "clear", "list"], "description": "add — добавить задачу; done/remove — отметить/удалить по index(1-based) или title; clear — очистить; list — показать список."},
                        "title": {"type": "string", "description": "Текст задачи (для add) или название для поиска (done/remove)."},
                        "index": {"type": "integer", "description": "Номер задачи (1-based) для done/remove."}
                    },
                    "required": ["action"]
                }
            }),
        ),
        (
            "_todo".to_string(),
            "todo_list".to_string(),
            serde_json::json!({
                "name": "todo_list",
                "description": "Показать текущий чек-лист задач агента (что сделано, что осталось).",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            }),
        ),
    ]
}

pub fn builtin_tools() -> Vec<(String, String, serde_json::Value)> {
    vec![
        (
            "_builtin".to_string(),
            "emit_signal".to_string(),
            serde_json::json!({
                "name": "emit_signal",
                "description": "Сохранить сигнал/маркер в сессию. Другие агенты, экстрактор и phase_router увидят его. Принимает key (имя сигнала) и value (произвольный JSON-объект с данными).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "key": {"type": "string", "description": "Имя сигнала, например 'validator_report' или 'phase'"},
                        "value": {"type": "object", "description": "Произвольный JSON с данными сигнала"}
                    },
                    "required": ["key", "value"]
                }
            }),
        ),
        (
            "_builtin".to_string(),
            "read_spill".to_string(),
            serde_json::json!({
                "name": "read_spill",
                "description": "Дочитать полный результат большого инструмента, сохранённый в файл spills (локатор приходит в сообщении '[РЕЗУЛЬТАТ ИНСТРУМЕНТА сохранён в файл spills]'). Принимает path (путь к spill-файлу); offset — 1-based позиция в символах (по умолчанию 1); limit — сколько символов прочитать (по умолчанию 16000, максимум 16000). Артефакт может быть большим — дочитывай ДИАПАЗОНАМИ по подсказкам 'Продолжай с offset=N', не копируй целиком.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Путь к spill-файлу (например spills/spill_agent_0.txt)"},
                        "offset": {"type": "integer", "description": "1-based позиция в символах, с какой начать чтение (по умолчанию 1)"},
                        "limit": {"type": "integer", "description": "Сколько символов прочитать (по умолчанию 16000, максимум 16000)"}
                    },
                    "required": ["path"]
                }
            }),
        ),
    ]
}

/// Схемы инструментов кодинга (SSOT — infra::tools::all_tools). Раскрывают
/// capability `code_read` / `code_write` из `tools:` в .md агента в набор схем.
///
/// read-only тулы (read_file, read_many_files, grep, glob, list_directory) —
/// доступны любому агенту БЕЗ плашки. Мутаторы (write_file, edit_file, bash)
/// внутри корня проекта — авто, вне корня — плашка пользователя.
#[allow(dead_code)] // capability-шов оркестратора — на вырост
pub fn code_tool_schemas(include_write: bool) -> Vec<(String, String, serde_json::Value)> {
    crate::infra::tools::tool_schemas(include_write, &[])
}

/// Явные имена тулов из `agent.tools` (помимо мета-наборов `code_read`/`code_write`/`todo`).
/// `tool_schemas` ДОБАВЛЯЕТ explicit-имена к базовому read-only набору (SSOT).
fn explicit_code_tools(agent: &crate::domain::agent_manager::AgentProfile) -> Vec<String> {
    agent
        .tools
        .iter()
        .filter(|t| *t != "code_read" && *t != "code_write" && *t != "todo")
        .cloned()
        .collect()
}

/// Полный набор схем кодинга для агента: мета-наборы + явные имена из `agent.tools`.
pub fn agent_code_tool_schemas(
    agent: &crate::domain::agent_manager::AgentProfile,
) -> Vec<(String, String, serde_json::Value)> {
    let explicit = explicit_code_tools(agent);
    if agent.tools.iter().any(|t| t == "code_write") {
        crate::infra::tools::tool_schemas(true, &explicit)
    } else if agent.tools.iter().any(|t| t == "code_read") {
        crate::infra::tools::tool_schemas(false, &explicit)
    } else if !explicit.is_empty() {
        crate::infra::tools::tool_schemas(false, &explicit)
    } else {
        Vec::new()
    }
}

/// Capability-шов (Слой 4.3): единая точка, где декларируется, что агент
/// *умеет* — какие встроенные инструменты, MCP-серверы и сабагенты ему доступны.
/// Ядро оркестратора спрашивает шов вместо хардкода; добавить/заменить
/// capability можно, не трогая цикл выполнения. Возвращает человекочитаемую
/// сводку (используется в промптах/логах и для согласования между агентами).
#[allow(dead_code)] // capability-шов оркестратора — на вырост
pub fn agent_capabilities(agent: &crate::domain::agent_manager::AgentProfile) -> Vec<String> {
    let mut caps = Vec::new();
    for t in &agent.tools {
        caps.push(format!("tool:{}", t));
    }
    for m in &agent.mcp_servers {
        caps.push(format!("mcp:{}", m));
    }
    for s in &agent.subagents {
        caps.push(format!("subagent:{}", s));
    }
    // Встроенные инструменты доступны всем агентам.
    for (_, name, _) in builtin_tools() {
        caps.push(format!("builtin:{}", name));
    }
    caps
}

/// Человекочитаемая сводка capability-шва для логов/промпта.
#[allow(dead_code)] // capability-шов оркестратора — на вырост
pub fn agent_capabilities_summary(agent: &crate::domain::agent_manager::AgentProfile) -> String {
    let caps = agent_capabilities(agent);
    if caps.is_empty() {
        return format!("Агент '{}' не имеет объявленных capability.", agent.id);
    }
    format!("Capability-шов агента '{}': {}", agent.id, caps.join(", "))
}

/// Find-only поиск рантайма (БЕЗ скачивания): SSOT-пробник «установлен ли» для
/// реестра возможностей (B1). Скачивания здесь нет и не будет — рантайм
/// остался только у стенда замеров LLM (`coding_bench`), граф его не трогает.
pub(crate) fn find_runtime_installed(runtime_name: &str) -> Option<PathBuf> {
    let target = env!("TARGET");
    let dev_name = format!("{}-{}.exe", runtime_name, target);
    let exe_name = format!("{}.exe", runtime_name);

    let exe = crate::infra::paths::exe_dir();
    for p in [
        exe.join(&exe_name),
        exe.join(&dev_name),
        exe.join("bin").join(&dev_name),
        PathBuf::from("bin").join(&dev_name),
    ] {
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// MCP-слой выведен из эксплуатации (04.12.2026) — здесь НЕТ пути запуска.
///
/// Все прежние MCP-серверы переписаны на нативные тулы (L1-крейты + L3-адаптеры),
/// каталог `mcp_servers/` архивирован и не поставляется. Скачивание рантайма из
/// этого пути удалено вместе со спавном: раньше здесь жил
/// `find_or_download_runtime("deno")` → `ensure_runtime_bin` → загрузка
/// `deno-x86_64-pc-windows-msvc.zip`, и на телефоне это была мёртвая загрузка
/// ~50 МБ при каждом обращении агента к MCP. Теперь объявленный `mcp_servers:`
/// не может вызвать ни сеть, ни процесс — только честную ошибку в лог.
///
/// Инструменты агента объявляются полем `tools:` фронтматтера `.md`
/// (нативные схемы хоста), а не MCP-серверами.
///
/// Границы `Clone + Send + Sync + 'static` сняты (17.12.2026): они остались от
/// удалённого спавна рантайма и больше не нужны — функция только логирует.
pub fn load_mcp_servers<L: Fn(String)>(log_cb: &L, mcp_names: &[String]) {
    if mcp_names.is_empty() {
        return;
    }
    let message = format!(
        "MCP-слой выведен из эксплуатации: объявленные серверы {mcp_names:?} не запустятся (рантайм из графового пути удалён). Перенесите инструменты в `tools:` фронтматтера агента."
    );
    log::error!("{message}");
    log_cb(format!("❌ {message}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::agent_manager::AgentProfile;

    /// Контракт выведенного из эксплуатации MCP-слоя: объявленный `mcp_servers:`
    /// даёт ЧЕСТНЫЙ отказ в лог и ничего не запускает. Скачивания рантайма и
    /// спавна процесса в этом пути больше нет вовсе (04.12.2026), поэтому
    /// платформенного гейта не нужно — проверяем сам контракт отказа.
    #[test]
    fn load_mcp_servers_refuses_and_reports_without_spawning() {
        let logged: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = logged.clone();
        let log_cb = move |msg: String| sink.lock().unwrap().push(msg);

        // Пустой список — тишина: агент без mcp_servers не должен получать шум.
        load_mcp_servers(&log_cb, &[]);
        assert!(logged.lock().unwrap().is_empty(), "пустой список не логируется");

        // Непустой — ровно одно сообщение с именами и подсказкой про `tools:`.
        load_mcp_servers(&log_cb, &["docs_fetcher".to_string()]);
        let msgs = logged.lock().unwrap();
        assert_eq!(msgs.len(), 1, "одно сообщение на вызов: {msgs:?}");
        assert!(msgs[0].contains("docs_fetcher"), "{}", msgs[0]);
        assert!(msgs[0].contains("tools:"), "подсказка куда переносить: {}", msgs[0]);
    }

    fn make_agent(tools: &[&str], mcp: &[&str], subs: &[&str]) -> AgentProfile {
        AgentProfile {
            id: "agent_x".to_string(),
            name: "Agent X".to_string(),
            description: String::new(),
            system_prompt: String::new(),
            mode: "worker".to_string(),
            mcp_servers: mcp.iter().map(|s| s.to_string()).collect(),
            subagents: subs.iter().map(|s| s.to_string()).collect(),
            folder: None,
            tools: tools.iter().map(|s| s.to_string()).collect(),
            current_date: false,
            temperature: None,
            vision: false,
            think_budget_chars: None,
            disable_reasoning: false,
            require_tool_call: false,
            visible: true,
        }
    }

    #[test]
    fn agent_capabilities_lists_declared_and_builtin() {
        let a = make_agent(&["custom_tool"], &["ast_analyzer"], &["helper"]);
        let caps = agent_capabilities(&a);
        assert!(caps.iter().any(|c| c == "tool:custom_tool"));
        assert!(caps.iter().any(|c| c == "mcp:ast_analyzer"));
        assert!(caps.iter().any(|c| c == "subagent:helper"));
        // Встроенные инструменты доступны всем агентам через шов.
        assert!(caps.iter().any(|c| c == "builtin:emit_signal"));
        assert!(caps.iter().any(|c| c == "builtin:read_spill"));
    }

    #[test]
    fn agent_capabilities_summary_is_readable() {
        let a = make_agent(&["custom_tool"], &["ast_analyzer"], &[]);
        let s = agent_capabilities_summary(&a);
        assert!(s.contains("agent_x"));
        assert!(s.contains("tool:custom_tool"));
    }

    #[test]
    fn code_read_schemas_are_readonly_only() {
        let a = make_agent(&["code_read"], &[], &[]);
        let schemas = agent_code_tool_schemas(&a);
        let names: Vec<String> = schemas.iter().map(|(_, n, _)| n.clone()).collect();
        assert!(names.contains(&"read_file".to_string()));
        assert!(
            !names.contains(&"write_file".to_string()),
            "code_read не должен давать write_file"
        );
        assert!(
            !names.contains(&"bash".to_string()),
            "code_read не должен давать bash"
        );
    }

    #[test]
    fn code_write_schemas_include_mutators() {
        let a = make_agent(&["code_write"], &[], &[]);
        let schemas = agent_code_tool_schemas(&a);
        let names: Vec<String> = schemas.iter().map(|(_, n, _)| n.clone()).collect();
        assert!(names.contains(&"read_file".to_string()));
        assert!(names.contains(&"write_file".to_string()));
        assert!(names.contains(&"edit_file".to_string()));
        assert!(names.contains(&"bash".to_string()));
    }

    #[test]
    fn explicit_tool_name_adds_mutator_to_readonly_base() {
        // `tools: ["bash"]` — explicit добавляет bash к read-only базе, но НЕ write_file.
        let a = make_agent(&["bash"], &[], &[]);
        let schemas = agent_code_tool_schemas(&a);
        let names: Vec<String> = schemas.iter().map(|(_, n, _)| n.clone()).collect();
        assert!(names.contains(&"bash".to_string()));
        assert!(names.contains(&"read_file".to_string()));
        assert!(!names.contains(&"write_file".to_string()));
    }

    #[test]
    fn no_code_tools_means_empty_schemas() {
        let a = make_agent(&[], &[], &[]);
        assert!(agent_code_tool_schemas(&a).is_empty());
    }
}
