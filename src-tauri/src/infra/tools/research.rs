//! 🔎 Capability исследовательских тулов: нативные `GithubSearch`,
//! `AcademicSearch`, `YoutubeSearch`, `WikipediaSearch`, `Weather` поверх
//! SSOT-ядра крейта `research-tools`.
//!
//! Нативная замена Deno MCP-серверов `github_search.ts`, `academic_search.ts`,
//! `youtube_search.ts`, `knowledge_api.ts`: контракт модели НЕ меняется —
//! имя, описание, inputSchema и формат вывода дословно прежние, меняется только
//! исполнение (из процесса хоста, без Deno-рантайма и дочерних процессов).
//! Работает и на Android: только сеть, никаких внешних процессов.

use serde_json::Value;

use crate::infra::tools::{Tool, ToolCtx, ToolError};

pub const RESEARCH_TOOL_NAMES: [&str; 5] = [
    "GithubSearch",
    "AcademicSearch",
    "YoutubeSearch",
    "WikipediaSearch",
    "Weather",
];

/// Мета-имя схем этих тулов в промпте агента.
const META: &str = "research";

pub fn is_research_tool(name: &str) -> bool {
    RESEARCH_TOOL_NAMES.contains(&name)
}

pub struct GithubSearchTool;

impl Tool for GithubSearchTool {
    fn name(&self) -> &str {
        research_tools::github::NAME
    }

    fn description(&self) -> &str {
        "Поиск по GitHub БЕЗ API-ключей (REST search API, лимит 10 запросов/мин): репозитории (звёзды, язык, лицензия, активность), issues (баги/обсуждения) или commits. Используй для: «найди библиотеку/репозиторий для X», «чем заменить X», «кто поддерживает X», «есть ли баг X в проекте Y». После поиска репозитория детали читай через FetchGithubReadme."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Поисковый запрос (например: 'rust tauri webview', 'tesseract ocr wrapper')" },
                "type": { "type": "string", "description": "Что искать: repositories (по умолчанию) | issues | commits" },
                "per_page": { "type": "number", "description": "Сколько результатов (по умолчанию 8, макс 15)" },
                "sort": { "type": "string", "description": "Сортировка: best_match (по умолчанию) | stars | updated" }
            },
            "required": ["query"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        research_tools::github::github_search(args).map_err(map_research_error)
    }
}

pub struct AcademicSearchTool;

impl Tool for AcademicSearchTool {
    fn name(&self) -> &str {
        research_tools::academic::NAME
    }

    fn description(&self) -> &str {
        "Поиск научных статей БЕЗ API-ключей (OpenAlex + fallback Crossref): заголовок, авторы, год, журнал, DOI, число цитирований, абстракт. Используй для: «научные исследования по X», «статьи по X», «что пишут в науке о X», «актуальные работы по X». Сортировка по релевантности или свежести."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Поисковый запрос (лучше на английском: 'LLM agentic workflow evaluation')" },
                "per_page": { "type": "number", "description": "Сколько результатов (по умолчанию 8, макс 15)" },
                "sort": { "type": "string", "description": "relevance (по умолчанию) | newest" }
            },
            "required": ["query"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        research_tools::academic::academic_search(args).map_err(map_research_error)
    }
}

pub struct YoutubeSearchTool;

impl Tool for YoutubeSearchTool {
    fn name(&self) -> &str {
        research_tools::youtube::NAME
    }

    fn description(&self) -> &str {
        "Поиск видео на YouTube БЕЗ API-ключей (парсинг страницы результатов): название, канал, просмотры, длительность, дата публикации, ссылка. Используй для: «найди видео/туториал по X», «лекции по X». Для транскрипта найденного видео используются другие инструменты."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Поисковый запрос (например: 'rust tauri tutorial')" },
                "max_results": { "type": "number", "description": "Сколько результатов (по умолчанию 8, макс 10)" }
            },
            "required": ["query"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        research_tools::youtube::youtube_search(args).map_err(map_research_error)
    }
}

pub struct WikipediaSearchTool;

impl Tool for WikipediaSearchTool {
    fn name(&self) -> &str {
        research_tools::knowledge::NAME_WIKIPEDIA
    }

    fn description(&self) -> &str {
        "Поиск фактов в Википедии (без API-ключа). Возвращает до 5 статей с кратким вступлением и ссылками. Для быстрых фактических справок."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Поисковый запрос, например 'столица Австралии'" },
                "lang": { "type": "string", "description": "Язык раздела Википедии (ru/en/de и т.д.), по умолчанию ru" }
            },
            "required": ["query"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        research_tools::knowledge::wikipedia_search(args).map_err(map_research_error)
    }
}

pub struct WeatherTool;

impl Tool for WeatherTool {
    fn name(&self) -> &str {
        research_tools::knowledge::NAME_WEATHER
    }

    fn description(&self) -> &str {
        "Текущая погода в городе (через wttr.in, без API-ключа). Вводить название города (можно на русском)."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "city": { "type": "string", "description": "Название города, например 'Москва' или 'London'" }
            },
            "required": ["city"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        research_tools::knowledge::weather(args).map_err(map_research_error)
    }
}

fn schema_of(tool: &dyn Tool) -> (String, String, Value) {
    (
        META.to_string(),
        tool.name().to_string(),
        serde_json::json!({
            "name": tool.name(),
            "description": tool.description(),
            "inputSchema": tool.parameters(),
        }),
    )
}

/// Схемы research-тулов для агентов с `tools: {GithubSearch: true, ...}`.
/// Порядок стабилен (как в `RESEARCH_TOOL_NAMES`) — паритет с TS-серверами.
pub fn research_tool_schemas(agent_tools: &[String]) -> Vec<(String, String, Value)> {
    let registry: [&dyn Tool; 5] = [
        &GithubSearchTool,
        &AcademicSearchTool,
        &YoutubeSearchTool,
        &WikipediaSearchTool,
        &WeatherTool,
    ];
    registry
        .iter()
        .filter(|tool| agent_tools.iter().any(|t| t == tool.name()))
        .map(|tool| schema_of(*tool))
        .collect()
}

/// Маппинг ошибок ядра в честный контракт тула.
/// `Input` → Usage, `Network` → Io (конкретная причина — в тексте).
pub fn map_research_error(err: research_tools::ResearchError) -> ToolError {
    match err {
        research_tools::ResearchError::Input(m) => ToolError::Usage(m),
        research_tools::ResearchError::Network(m) => ToolError::Io(m),
    }
}

/// Исполнение research-тула по имени. `None` — имя не наше.
pub fn execute_research_tool(
    name: &str,
    args: &Value,
    ctx: &ToolCtx,
) -> Option<Result<String, ToolError>> {
    match name {
        n if n == GithubSearchTool.name() => Some(GithubSearchTool.execute(args, ctx)),
        n if n == AcademicSearchTool.name() => Some(AcademicSearchTool.execute(args, ctx)),
        n if n == YoutubeSearchTool.name() => Some(YoutubeSearchTool.execute(args, ctx)),
        n if n == WikipediaSearchTool.name() => Some(WikipediaSearchTool.execute(args, ctx)),
        n if n == WeatherTool.name() => Some(WeatherTool.execute(args, ctx)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_match_ts_contract_names() {
        assert_eq!(GithubSearchTool.name(), "GithubSearch");
        assert_eq!(AcademicSearchTool.name(), "AcademicSearch");
        assert_eq!(YoutubeSearchTool.name(), "YoutubeSearch");
        assert_eq!(WikipediaSearchTool.name(), "WikipediaSearch");
        assert_eq!(WeatherTool.name(), "Weather");
        assert_eq!(RESEARCH_TOOL_NAMES.len(), 5);
    }

    #[test]
    fn is_research_tool_matches_exact_names() {
        assert!(is_research_tool("GithubSearch"));
        assert!(is_research_tool("Weather"));
        assert!(!is_research_tool("github_search"));
        assert!(!is_research_tool("WebSearch"));
        assert!(!is_research_tool("excel_apply"));
    }

    #[test]
    fn schemas_only_for_granted_tools() {
        let none = research_tool_schemas(&[]);
        assert!(none.is_empty());

        let one = research_tool_schemas(&["Weather".to_string()]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "research");
        assert_eq!(one[0].1, "Weather");
        assert_eq!(one[0].2["inputSchema"]["properties"]["city"]["type"], "string");
        assert_eq!(one[0].2["inputSchema"]["required"][0], "city");

        let all = research_tool_schemas(&RESEARCH_TOOL_NAMES.map(|s| s.to_string()));
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn github_schema_keeps_ts_fields() {
        let schemas = research_tool_schemas(&["GithubSearch".to_string()]);
        for key in ["query", "type", "per_page", "sort"] {
            assert!(
                schemas[0].2["inputSchema"]["properties"].get(key).is_some(),
                "свойство {key} обязано остаться в схеме (контракт TS-сервера)"
            );
        }
    }

    #[test]
    fn all_research_tools_are_readonly() {
        // Сеть-тулы ничего не пишут на диск → авто-доступ без плашки.
        let registry: [&dyn Tool; 5] = [
            &GithubSearchTool,
            &AcademicSearchTool,
            &YoutubeSearchTool,
            &WikipediaSearchTool,
            &WeatherTool,
        ];
        for tool in registry {
            assert!(tool.is_readonly(), "{} обязан быть read-only", tool.name());
            assert!(tool.required_capabilities().is_empty(), "{} — только сеть", tool.name());
        }
    }

    #[test]
    fn error_mapping_is_honest() {
        let usage = map_research_error(research_tools::ResearchError::Input("укажи query".into()));
        assert!(matches!(usage, ToolError::Usage(_)));
        let io = map_research_error(research_tools::ResearchError::Network("HTTP 503".into()));
        assert!(matches!(io, ToolError::Io(_)));
        assert!(io.to_string().contains("HTTP 503"));
    }

    #[test]
    fn unknown_name_is_none_not_error() {
        let ctx = dummy_ctx();
        assert!(execute_research_tool("nope", &Value::Null, &ctx).is_none());
    }

    #[test]
    fn empty_query_returns_usage_without_network() {
        // Валидация ДО сети: ошибка ввода не должна уходить в HTTP.
        let ctx = dummy_ctx();
        let out = execute_research_tool("GithubSearch", &serde_json::json!({"query": ""}), &ctx);
        assert!(matches!(out, Some(Err(ToolError::Usage(_)))));
    }

    // Минимальный контекст: execute валидирует аргументы до обращения к сети,
    // поэтому поля ctx для этих кейсов не читаются.
    fn dummy_ctx() -> ToolCtx<'static> {
        use std::path::Path;
        ToolCtx {
            workspace_root: Path::new("."),
            write_root: Path::new("."),
            write_outside: crate::infra::tools::WriteOutside::Deny,
            session_id: "test",
            approver: crate::infra::permissions::test_approver(),
            agent_id: "test",
            bins_dir: Path::new("."),
            image_artifacts: None,
        }
    }
}
