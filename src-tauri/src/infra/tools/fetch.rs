//! 🌐 Capability чтения веб-страниц: нативные `WebFetch`, `WebFetchBatch`,
//! `FetchArticle`, `FetchGithubReadme` поверх SSOT-ядра крейта `fetch-tools`.
//!
//! Нативная замена Deno MCP-сервера `docs_fetcher.ts`: контракт модели НЕ
//! меняется — имя, описание, inputSchema и формат вывода дословно прежние,
//! меняется только исполнение (из процесса хоста, без Deno-рантайма и
//! дочерних процессов). Работает и на Android: только сеть.
//! SSRF-гард (порт `checkUrl`) проверяет КАЖДЫЙ хоп редиректа.

use serde_json::Value;

use crate::infra::tools::{Tool, ToolCtx, ToolError};

pub const FETCH_TOOL_NAMES: [&str; 4] = [
    "WebFetch",
    "WebFetchBatch",
    "FetchArticle",
    "FetchGithubReadme",
];

const META: &str = "fetch";

pub fn is_fetch_tool(name: &str) -> bool {
    FETCH_TOOL_NAMES.contains(&name)
}

pub struct WebFetchTool;

impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        fetch_tools::docs::NAME_WEB_FETCH
    }

    fn description(&self) -> &str {
        "Скачать веб-страницу по URL и извлечь читаемый текст (защита от SSRF: только публичные http/https адреса). Если полный текст не извлекается (JS-рендер/защита) — возвращает метаданные страницы (title, описание, canonical) как зацепку."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "URL адрес страницы" }
            },
            "required": ["url"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        fetch_tools::docs::web_fetch(args).map_err(map_fetch_error)
    }
}

pub struct WebFetchBatchTool;

impl Tool for WebFetchBatchTool {
    fn name(&self) -> &str {
        fetch_tools::docs::NAME_WEB_FETCH_BATCH
    }

    fn description(&self) -> &str {
        "Батч-чтение до 5 URL одним вызовом (паттерн scira browsePage): каждый URL обрабатывается как WebFetch, результат — список блоков с пометкой ok/ошибка. Используй после поиска, чтобы открыть несколько релевантных ссылок сразу."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "urls": { "type": "array", "items": { "type": "string" }, "description": "Массив URL (1-5)" }
            },
            "required": ["urls"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        fetch_tools::docs::web_fetch_batch(args).map_err(map_fetch_error)
    }
}

pub struct FetchArticleTool;

impl Tool for FetchArticleTool {
    fn name(&self) -> &str {
        fetch_tools::docs::NAME_FETCH_ARTICLE
    }

    fn description(&self) -> &str {
        "Извлечь полный текст статьи с сайтов: blog.csdn.net (CSDN), juejin.cn (Juejin), linux.do (Discourse-форум). Валидация URL по домену."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "URL статьи (например https://blog.csdn.net/xxx/article/details/123)" },
                "type": { "type": "string", "description": "Тип сайта: csdn | juejin | linuxdo" }
            },
            "required": ["url", "type"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        fetch_tools::docs::fetch_article(args).map_err(map_fetch_error)
    }
}

pub struct FetchGithubReadmeTool;

impl Tool for FetchGithubReadmeTool {
    fn name(&self) -> &str {
        fetch_tools::docs::NAME_FETCH_GITHUB_README
    }

    fn description(&self) -> &str {
        "Загрузить README репозитория GitHub (raw.githubusercontent, без API-ключей). Поддерживает https://github.com/owner/repo и git@github.com:owner/repo.git."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "URL репозитория GitHub" }
            },
            "required": ["url"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        fetch_tools::docs::fetch_github_readme(args).map_err(map_fetch_error)
    }
}

pub fn map_fetch_error(err: fetch_tools::FetchError) -> ToolError {
    match err {
        fetch_tools::FetchError::Input(m) => ToolError::Usage(m),
        fetch_tools::FetchError::Network(m) => ToolError::Io(m),
    }
}

/// Схемы fetch-тулов для агентов с `tools: {WebFetch: true, ...}`.
pub fn fetch_tool_schemas(agent_tools: &[String]) -> Vec<(String, String, Value)> {
    let registry: [&dyn Tool; 4] = [
        &WebFetchTool,
        &WebFetchBatchTool,
        &FetchArticleTool,
        &FetchGithubReadmeTool,
    ];
    registry
        .iter()
        .filter(|tool| agent_tools.iter().any(|t| t == tool.name()))
        .map(|tool| {
            (
                META.to_string(),
                tool.name().to_string(),
                serde_json::json!({
                    "name": tool.name(),
                    "description": tool.description(),
                    "inputSchema": tool.parameters(),
                }),
            )
        })
        .collect()
}

pub fn execute_fetch_tool(
    name: &str,
    args: &Value,
    ctx: &ToolCtx,
) -> Option<Result<String, ToolError>> {
    match name {
        n if n == WebFetchTool.name() => Some(WebFetchTool.execute(args, ctx)),
        n if n == WebFetchBatchTool.name() => Some(WebFetchBatchTool.execute(args, ctx)),
        n if n == FetchArticleTool.name() => Some(FetchArticleTool.execute(args, ctx)),
        n if n == FetchGithubReadmeTool.name() => Some(FetchGithubReadmeTool.execute(args, ctx)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_ts_contract() {
        assert_eq!(WebFetchTool.name(), "WebFetch");
        assert_eq!(WebFetchBatchTool.name(), "WebFetchBatch");
        assert_eq!(FetchArticleTool.name(), "FetchArticle");
        assert_eq!(FetchGithubReadmeTool.name(), "FetchGithubReadme");
        assert_eq!(FETCH_TOOL_NAMES.len(), 4);
    }

    #[test]
    fn is_fetch_tool_matches_exact_names() {
        assert!(is_fetch_tool("WebFetch"));
        assert!(is_fetch_tool("FetchGithubReadme"));
        assert!(!is_fetch_tool("WebSearch"));
        assert!(!is_fetch_tool("webfetch"));
    }

    #[test]
    fn schemas_only_for_granted_tools() {
        assert!(fetch_tool_schemas(&[]).is_empty());
        let one = fetch_tool_schemas(&["WebFetch".to_string()]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "fetch");
        assert_eq!(one[0].2["inputSchema"]["required"][0], "url");

        let all = fetch_tool_schemas(&FETCH_TOOL_NAMES.map(|s| s.to_string()));
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn article_schema_requires_url_and_type() {
        let schemas = fetch_tool_schemas(&["FetchArticle".to_string()]);
        let required = &schemas[0].2["inputSchema"]["required"];
        assert_eq!(required[0], "url");
        assert_eq!(required[1], "type");
    }

    #[test]
    fn all_fetch_tools_are_readonly_and_cross_platform() {
        let registry: [&dyn Tool; 4] = [
            &WebFetchTool,
            &WebFetchBatchTool,
            &FetchArticleTool,
            &FetchGithubReadmeTool,
        ];
        for tool in registry {
            assert!(tool.is_readonly(), "{} обязан быть read-only", tool.name());
            assert!(
                tool.required_capabilities().is_empty(),
                "{} — только сеть, доступен и на Android",
                tool.name()
            );
        }
    }

    #[test]
    fn error_mapping_is_honest() {
        let usage = map_fetch_error(fetch_tools::FetchError::Input("нет url".into()));
        assert!(matches!(usage, ToolError::Usage(_)));
        let io = map_fetch_error(fetch_tools::FetchError::Network("антибот".into()));
        assert!(matches!(io, ToolError::Io(_)));
        assert!(io.to_string().contains("антибот"));
    }
}