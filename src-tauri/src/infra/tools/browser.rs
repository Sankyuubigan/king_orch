//! 🌐 Capability браузера: нативные `BrowserFetch`, `BrowserSearch`,
//! `BrowserSession`, `BrowserDownload` поверх SSOT-ядра крейта `browser-tools`.
//!
//! Нативная замена Deno MCP-сервера `browser.ts` (puppeteer-core + jsdom +
//! readability из npm): контракт модели (имя, описание, inputSchema, формат
//! вывода) дословно прежний, меняется только исполнение — Chrome запускается
//! как процесс, управление идёт по CDP из Rust, npm-зависимостей нет.
//!
//! Desktop-only: на Android нет исполняемого Chrome для спавна, поэтому тулы
//! не инжектятся (схемы пусты) — см. мобильные заглушки в `infra/mod.rs`.

use serde_json::Value;

use crate::infra::tools::{Tool, ToolCtx, ToolError};

pub const BROWSER_TOOL_NAMES: [&str; 4] = [
    "BrowserFetch",
    "BrowserSearch",
    "BrowserSession",
    "BrowserDownload",
];

const META: &str = "browser";

pub fn is_browser_tool(name: &str) -> bool {
    BROWSER_TOOL_NAMES.contains(&name)
}

/// Конфигурация крейта: `bins_dir` — от хоста, Chrome — из его загрузчика
/// (авто-докачка Chrome-for-Testing, `bin_downloader::ensure_chrome_bin`).
fn config(ctx: &ToolCtx) -> Result<browser_tools::BrowserConfig, ToolError> {
    let exe = crate::infra::bin_downloader::ensure_chrome_bin(ctx.bins_dir, &|msg: String| {
        log::info!("{msg}");
    })
    .map_err(|e| {
        ToolError::NotFound(format!(
            "Chrome не найден. Авто-докачка не удалась — {e} (см. bins/chrome/)"
        ))
    })?;
    Ok(browser_tools::BrowserConfig {
        chrome_exe: exe,
        profiles_dir: ctx.bins_dir.join("browser_profiles"),
        pdf_dir: ctx.bins_dir.join("browser_pdf"),
    })
}

fn map_browser_error(err: browser_tools::BrowserError) -> ToolError {
    match err {
        browser_tools::BrowserError::Input(m) => ToolError::Usage(m),
        browser_tools::BrowserError::Runtime(m) => ToolError::Io(m),
    }
}

pub struct BrowserFetchTool;

impl Tool for BrowserFetchTool {
    fn name(&self) -> &str {
        browser_tools::tools::NAME_FETCH
    }

    fn description(&self) -> &str {
        "Получить содержимое веб-страницы с поддержкой JavaScript. mode=auto: сначала быстрый HTTP-fetch (SSRF-защита, таймаут), при Cloudflare/Anubis/ошибке — автоматический рендер в Chrome. mode=render: принудительный рендер (JS-сайты). mode=fast: только быстрый fetch. mode=pdf: рендер + сохранение PDF в bins/browser_pdf (PDF-спасение, путь вернётся в ответе). Конвертация DOM в markdown. Разрешены только публичные http/https URL; allowPrivate=true снимает SSRF-блок (не рекомендуется)."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "URL страницы" },
                "mode": { "type": "string", "enum": ["auto", "fast", "render", "pdf"], "description": "Режим получения (по умолчанию auto)" },
                "timeout": { "type": "number", "description": "Таймаут в мс (по умолчанию 30000, максимум 120000)" },
                "maxLength": { "type": "number", "description": "Максимум символов ответа (по умолчанию 20000)" },
                "allowPrivate": { "type": "boolean", "description": "Разрешить приватные адреса (по умолчанию false)" }
            },
            "required": ["url"]
        })
    }

    fn is_readonly(&self) -> bool {
        // PDF пишется только в bins/browser_pdf (служебная зона), данные юзера не трогает.
        true
    }

    fn execute(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let cfg = config(ctx)?;
        browser_tools::tools::browser_fetch(args, &cfg).map_err(map_browser_error)
    }
}

pub struct BrowserSearchTool;

impl Tool for BrowserSearchTool {
    fn name(&self) -> &str {
        browser_tools::tools::NAME_SEARCH
    }

    fn description(&self) -> &str {
        "Поиск в веб через движок (startpage/google/bing/duckduckgo) с рендером страницы результатов — обходит Anubis (Startpage) и Cloudflare. Возвращает пронумерованный список [заголовок](url) + сниппет. Полезен, когда обычный web_search падает на защите."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Поисковый запрос" },
                "engine": { "type": "string", "enum": ["startpage", "google", "bing", "duckduckgo"], "description": "Поисковик (по умолчанию startpage)" },
                "maxResults": { "type": "number", "description": "Сколько результатов вернуть (по умолчанию 8, максимум 20)" },
                "timeout": { "type": "number", "description": "Таймаут в мс (по умолчанию 30000)" }
            },
            "required": ["query"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let cfg = config(ctx)?;
        browser_tools::tools::browser_search(args, &cfg).map_err(map_browser_error)
    }
}

pub struct BrowserSessionTool;

impl Tool for BrowserSessionTool {
    fn name(&self) -> &str {
        browser_tools::tools::NAME_SESSION
    }

    fn description(&self) -> &str {
        "Управление браузерными сессиями: куки сохраняются в профиле (bins/browser_profiles/<имя>) и персистентны между вызовами. list — показать профили и сохранённые PDF; clear — удалить профиль (сбросить куки/логины)."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["list", "clear"], "description": "Действие (по умолчанию list)" },
                "session": { "type": "string", "description": "Имя сессии для clear (по умолчанию default)" }
            },
            "required": ["action"]
        })
    }

    fn is_readonly(&self) -> bool {
        // clear удаляет ТОЛЬКО служебный профиль браузера в bins, не данные юзера.
        true
    }

    fn execute(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let cfg = config(ctx)?;
        browser_tools::tools::browser_session(args, &cfg).map_err(map_browser_error)
    }
}

pub struct BrowserDownloadTool;

impl Tool for BrowserDownloadTool {
    fn name(&self) -> &str {
        browser_tools::tools::NAME_DOWNLOAD
    }

    fn description(&self) -> &str {
        "Скачивает файл через headless Chrome (BoringSSL — обход DPI/block). Chrome использует тот же TLS-стек что и обычный браузер, поэтому Kaspersky/DPI пропускает трафик. Возвращает путь к скачанному файлу и размер в байтах."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "URL для скачивания" },
                "outputPath": { "type": "string", "description": "Путь для сохранения файла (обязательно)" },
                "timeout": { "type": "number", "description": "Таймаут в мс (по умолчанию 300000, макс 600000)" }
            },
            "required": ["url", "outputPath"]
        })
    }

    fn is_readonly(&self) -> bool {
        // Пишет файл по ЯВНО указанному агенту пути — как TS-сервер.
        false
    }

    fn execute(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let cfg = config(ctx)?;
        browser_tools::tools::browser_download(args, &cfg).map_err(map_browser_error)
    }
}

/// Схемы браузерных тулов для агентов с `tools: {BrowserFetch: true, ...}`.
pub fn browser_tool_schemas(agent_tools: &[String]) -> Vec<(String, String, Value)> {
    let registry: [&dyn Tool; 4] = [
        &BrowserFetchTool,
        &BrowserSearchTool,
        &BrowserSessionTool,
        &BrowserDownloadTool,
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

pub fn execute_browser_tool(
    name: &str,
    args: &Value,
    ctx: &ToolCtx,
) -> Option<Result<String, ToolError>> {
    match name {
        n if n == BrowserFetchTool.name() => Some(BrowserFetchTool.execute(args, ctx)),
        n if n == BrowserSearchTool.name() => Some(BrowserSearchTool.execute(args, ctx)),
        n if n == BrowserSessionTool.name() => Some(BrowserSessionTool.execute(args, ctx)),
        n if n == BrowserDownloadTool.name() => Some(BrowserDownloadTool.execute(args, ctx)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_ts_contract() {
        assert_eq!(BrowserFetchTool.name(), "BrowserFetch");
        assert_eq!(BrowserSearchTool.name(), "BrowserSearch");
        assert_eq!(BrowserSessionTool.name(), "BrowserSession");
        assert_eq!(BrowserDownloadTool.name(), "BrowserDownload");
        assert_eq!(BROWSER_TOOL_NAMES.len(), 4);
    }

    #[test]
    fn is_browser_tool_matches_exact_names() {
        assert!(is_browser_tool("BrowserFetch"));
        assert!(is_browser_tool("BrowserDownload"));
        assert!(!is_browser_tool("browser_fetch"));
        assert!(!is_browser_tool("WebFetch"));
    }

    #[test]
    fn schemas_only_for_granted_tools() {
        assert!(browser_tool_schemas(&[]).is_empty());
        let one = browser_tool_schemas(&["BrowserFetch".to_string()]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "browser");
        assert_eq!(one[0].2["inputSchema"]["required"][0], "url");
        let all = browser_tool_schemas(&BROWSER_TOOL_NAMES.map(|s| s.to_string()));
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn fetch_schema_keeps_ts_fields() {
        let schemas = browser_tool_schemas(&["BrowserFetch".to_string()]);
        for key in ["url", "mode", "timeout", "maxLength", "allowPrivate"] {
            assert!(
                schemas[0].2["inputSchema"]["properties"].get(key).is_some(),
                "свойство {key} обязано остаться в схеме (контракт TS-сервера)"
            );
        }
    }

    #[test]
    fn download_schema_requires_url_and_output_path() {
        let schemas = browser_tool_schemas(&["BrowserDownload".to_string()]);
        let required = &schemas[0].2["inputSchema"]["required"];
        assert_eq!(required[0], "url");
        assert_eq!(required[1], "outputPath");
    }

    #[test]
    fn error_mapping_is_honest() {
        let usage = map_browser_error(browser_tools::BrowserError::Input("нет url".into()));
        assert!(matches!(usage, ToolError::Usage(_)));
        let io = map_browser_error(browser_tools::BrowserError::Runtime("Chrome не найден".into()));
        assert!(matches!(io, ToolError::Io(_)));
        assert!(io.to_string().contains("Chrome не найден"));
    }
}