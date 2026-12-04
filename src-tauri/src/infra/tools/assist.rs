//! 🧰 Вспомогательные нативные тулы: `GetCurrentTime` и `ReadSection`.
//!
//! Нативная замена Deno MCP-серверов `time.ts` и `markdown_section_reader.ts`:
//! контракт модели (имя, описание, inputSchema, формат вывода) НЕ меняется,
//! меняется только исполнение — из процесса хоста, без Deno-рантайма и
//! дочерних процессов (работает и на Android).
//!
//! Объявленное отличие `GetCurrentTime` от TS: ключи JSON-объекта сериализуются
//! в порядке `serde_json` (алфавитном), а не в порядке вставки как в JS. Для
//! JSON-объекта порядок ключей незначим, состав полей и значения — 1-в-1.

use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, Timelike, Utc};
use regex::Regex;
use serde_json::Value;

use crate::infra::tools::{Tool, ToolCtx, ToolError};

pub const ASSIST_TOOL_NAMES: [&str; 2] = ["GetCurrentTime", "ReadSection"];

const META: &str = "assist";

const WEEKDAYS: [&str; 7] = [
    "понедельник",
    "вторник",
    "среда",
    "четверг",
    "пятница",
    "суббота",
    "воскресенье",
];
const MONTHS: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];

pub fn is_assist_tool(name: &str) -> bool {
    ASSIST_TOOL_NAMES.contains(&name)
}

// ───────────────────────────── GetCurrentTime ─────────────────────────────

/// Текущая дата/время. Компактный JSON — порт `JSON.stringify(obj, null, 0)`.
pub fn get_current_time(args: &Value) -> Result<String, String> {
    let requested = args
        .get("timezone")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let now_utc = Utc::now();
    let utc_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let (timezone, year, month, day, hour, minute, second, weekday_idx) = if requested.is_empty() {
        // Системная таймзона: имя — IANA (порт
        // `Intl.DateTimeFormat().resolvedOptions().timeZone`).
        let name = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
        let dt = Local::now();
        (
            name,
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.weekday().num_days_from_monday(),
        )
    } else {
        let tz: chrono_tz::Tz = requested.parse().map_err(|_| {
            format!(
                "GetCurrentTime: неизвестная таймзона \"{requested}\". Используй IANA-имя (например, \"Europe/Moscow\", \"America/New_York\") или оставь пустым для системной."
            )
        })?;
        let dt = now_utc.with_timezone(&tz);
        (
            tz.name().to_string(),
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.weekday().num_days_from_monday(),
        )
    };

    let date_iso = format!("{year:04}-{month:02}-{day:02}");
    let time = format!("{hour:02}:{minute:02}:{second:02}");
    let date_ru = format!("{day:02}.{month:02}.{year:04}");
    let weekday = WEEKDAYS[weekday_idx as usize].to_string();
    let date_ru_human = format!(
        "{weekday}, {day} {} {year}",
        MONTHS[(month as usize).saturating_sub(1)]
    );
    let datetime = format!("{date_iso}T{time}");

    Ok(serde_json::json!({
        "timezone": timezone,
        "datetime": datetime,
        "date_iso": date_iso,
        "date_ru": date_ru,
        "date_ru_human": date_ru_human,
        "time": time,
        "weekday": weekday,
        "weekday_index": weekday_idx,
        "utc_iso": utc_iso,
    })
    .to_string())
}

// ───────────────────────────── ReadSection ─────────────────────────────

/// Каталоги, которые нечёткий поиск `.md` не обходит (порт `skipDirs`).
const SKIP_DIRS: [&str; 5] = ["node_modules", "target", "dist", ".git", ".svn"];

fn tokenize(name: &str) -> Vec<String> {
    name.split(['_', '-'])
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

/// Нечёткий поиск `.md` по токенам basename — порт `fuzzyFindMd`.
pub fn fuzzy_find_md(root: &Path, wanted_base: &str) -> Vec<PathBuf> {
    let base = wanted_base.trim_end_matches(".md").to_lowercase();
    let wanted_tokens = tokenize(&base);
    let mut found: Vec<(f64, PathBuf)> = Vec::new();

    fn walk(dir: &Path, wanted: &[String], found: &mut Vec<(f64, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !SKIP_DIRS.contains(&name.as_str()) {
                    walk(&path, wanted, found);
                }
            } else if kind.is_file() {
                let file_name = entry.file_name().to_string_lossy().to_string();
                let lower = file_name.to_lowercase();
                if !lower.ends_with(".md") {
                    continue;
                }
                let file_tokens = tokenize(lower.trim_end_matches(".md"));
                let intersection = wanted
                    .iter()
                    .filter(|t| file_tokens.contains(t))
                    .count();
                let ratio = intersection as f64 / (wanted.len().max(1)) as f64;
                if ratio >= 0.5 {
                    let score = (file_tokens.len() as i64 - wanted.len() as i64).abs() as f64
                        + (1.0 - ratio) * 10.0;
                    found.push((score, path.clone()));
                }
            }
        }
    }

    walk(root, &wanted_tokens, &mut found);
    found.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.as_os_str().len().cmp(&b.1.as_os_str().len()))
    });
    found.into_iter().take(5).map(|(_, p)| p).collect()
}

/// Извлечь секцию markdown от строки заголовка до следующего `#`/`##` — порт `readSection`.
pub fn read_section_from(content: &str, heading: &str, display_path: &str) -> String {
    let escaped = regex::escape(heading);
    // Rust-`regex` не поддерживает look-ahead (нет по дизайну крейта), поэтому
    // TS-шаблон `^<heading>(?=\s|$).*$` переписан эквивалентом без него:
    // опциональный хвост строки (пробел/таб/CR + остаток). `$` при `(?m)`
    // матчит конец строки — семантика «заголовок занимает строку» сохранена.
    let heading_re = Regex::new(&format!(r"(?m)^{escaped}(?:[ \t\r].*)?$"))
        .expect("экранированный заголовок даёт валидную регулярку");
    let Some(m) = heading_re.find(content) else {
        return format!("Секция с заголовком \"{heading}\" не найдена в файле {display_path}");
    };

    let start = m.start();
    let after_heading = m.end();
    let rest = &content[after_heading..];
    let next_re = Regex::new(r"(?m)^#{1,2}[ \t]").expect("константная регулярка");
    let end = match next_re.find(rest) {
        Some(n) => after_heading + n.start(),
        None => content.len(),
    };
    content[start..end].trim().to_string()
}

/// Чтение секции markdown-файла с нечётким фолбэком по имени файла.
pub fn read_section(args: &Value, root: &Path) -> Result<String, ToolError> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let heading = args
        .get("heading")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if raw_path.is_empty() || heading.is_empty() {
        return Err(ToolError::Usage(
            "ReadSection: укажи 'path' и 'heading'.".to_string(),
        ));
    }

    let candidate = Path::new(&raw_path);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };

    if !resolved.exists() {
        let base = resolved
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let candidates = fuzzy_find_md(root, &base);
        if let Some(best) = candidates.first() {
            log::warn!(
                "[ReadSection] Файл не найден: {}; использован нечёткий фолбэк: {}",
                resolved.display(),
                best.display()
            );
            let content = std::fs::read_to_string(best).map_err(|e| {
                ToolError::Io(format!("ReadSection: не удалось прочитать {}: {e}", best.display()))
            })?;
            return Ok(read_section_from(
                &content,
                &heading,
                &best.display().to_string(),
            ));
        }
        return Err(ToolError::Usage(format!(
            "Файл не найден: {}",
            resolved.display()
        )));
    }

    let content = std::fs::read_to_string(&resolved).map_err(|e| {
        ToolError::Io(format!(
            "ReadSection: не удалось прочитать {}: {e}",
            resolved.display()
        ))
    })?;
    Ok(read_section_from(
        &content,
        &heading,
        &resolved.display().to_string(),
    ))
}

// ───────────────────────────── Tool implementations ─────────────────────────────

pub struct GetCurrentTimeTool;

impl Tool for GetCurrentTimeTool {
    fn name(&self) -> &str {
        "GetCurrentTime"
    }

    fn description(&self) -> &str {
        "Текущая дата и время (без API-ключей). По умолчанию — системная таймзона; можно указать IANA-таймзону (например \"Europe/Moscow\"). Возвращает дату (ISO и по-русски), время, день недели и UTC."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "timezone": { "type": "string", "description": "Опционально: IANA-имя таймзоны (например 'Europe/Moscow'). Без него — системная таймзона." }
            }
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, _ctx: &ToolCtx) -> Result<String, ToolError> {
        get_current_time(args).map_err(|e| {
            if e.starts_with("GetCurrentTime: неизвестная таймзона") {
                ToolError::Usage(e)
            } else {
                ToolError::Io(e)
            }
        })
    }
}

pub struct ReadSectionTool;

impl Tool for ReadSectionTool {
    fn name(&self) -> &str {
        "ReadSection"
    }

    fn description(&self) -> &str {
        "Извлечь содержимое секции из markdown-файла по заголовку. Возвращает текст от указанного заголовка до следующего заголовка того же(#) или более высокого(##) уровня, либо до конца файла."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Путь к .md файлу (относительный или абсолютный)" },
                "heading": { "type": "string", "description": "Заголовок для поиска, например '## 3' или '## Введение'" }
            },
            "required": ["path", "heading"]
        })
    }

    fn is_readonly(&self) -> bool {
        true
    }

    fn execute(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        read_section(args, ctx.workspace_root)
    }
}

/// Схемы вспомогательных тулов для агентов с `tools: {GetCurrentTime: true, ...}`.
pub fn assist_tool_schemas(agent_tools: &[String]) -> Vec<(String, String, Value)> {
    let registry: [&dyn Tool; 2] = [&GetCurrentTimeTool, &ReadSectionTool];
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

pub fn execute_assist_tool(
    name: &str,
    args: &Value,
    ctx: &ToolCtx,
) -> Option<Result<String, ToolError>> {
    match name {
        n if n == GetCurrentTimeTool.name() => Some(GetCurrentTimeTool.execute(args, ctx)),
        n if n == ReadSectionTool.name() => Some(ReadSectionTool.execute(args, ctx)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_json_has_all_ts_fields() {
        let out = get_current_time(&serde_json::json!({"timezone": "Europe/Moscow"}))
            .expect("Москва — валидная IANA-таймзона");
        let v: Value = serde_json::from_str(&out).expect("вывод — валидный JSON");
        for key in [
            "timezone",
            "datetime",
            "date_iso",
            "date_ru",
            "date_ru_human",
            "time",
            "weekday",
            "weekday_index",
            "utc_iso",
        ] {
            assert!(v.get(key).is_some(), "поле {key} обязано быть в ответе");
        }
        assert_eq!(v["timezone"], "Europe/Moscow");
        assert!(v["utc_iso"].as_str().unwrap().ends_with('Z'));
        // datetime — локальное время для указанной зоны, формат ISO без Z.
        let datetime = v["datetime"].as_str().unwrap();
        assert_eq!(datetime.len(), 19, "datetime: {datetime}");
        assert!(v["weekday_index"].as_i64().unwrap() <= 6);
    }

    #[test]
    fn unknown_timezone_is_honest_usage_error() {
        let err = get_current_time(&serde_json::json!({"timezone": "Mars/Olympus"}))
            .expect_err("неизвестная зона обязана быть отказом");
        assert!(err.contains("неизвестная таймзона \"Mars/Olympus\""));
        assert!(err.contains("Europe/Moscow"), "текст подсказывает IANA-имя");
    }

    #[test]
    fn empty_timezone_uses_system_and_never_fails() {
        let out = get_current_time(&serde_json::json!({})).expect("системная зона всегда доступна");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(!v["timezone"].as_str().unwrap().is_empty());
    }

    #[test]
    fn date_ru_is_day_month_year() {
        let out = get_current_time(&serde_json::json!({"timezone": "UTC"})).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let date_ru = v["date_ru"].as_str().unwrap();
        let parts: Vec<&str> = date_ru.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].len(), 2, "день — два разряда: {date_ru}");
        assert_eq!(parts[1].len(), 2, "месяц — два разряда: {date_ru}");
        assert_eq!(parts[2].len(), 4, "год — четыре разряда: {date_ru}");
        assert!(v["date_ru_human"].as_str().unwrap().contains(','));
    }

    #[test]
    fn section_extracted_until_next_heading() {
        let md = "## Один\nтекст один\n\n## Два\nтекст два\n";
        let got = read_section_from(md, "## Один", "f.md");
        assert_eq!(got, "## Один\nтекст один");
    }

    #[test]
    fn section_missing_returns_honest_text_not_error() {
        let got = read_section_from("# A\nx\n", "## Нет", "f.md");
        assert!(got.contains("не найдена в файле f.md"));
    }

    #[test]
    fn section_to_end_of_file_when_no_next_heading() {
        let md = "## Хвост\nстрока 1\nстрока 2";
        assert_eq!(read_section_from(md, "## Хвост", "f.md"), md);
    }

    #[test]
    fn heading_regex_metachars_are_escaped() {
        // '## 3.1' содержал бы '.' как «любой символ» без экранирования.
        let md = "## 3x1\nневерно\n\n## 3.1\nверно\n";
        let got = read_section_from(md, "## 3.1", "f.md");
        assert!(got.contains("верно"));
        assert!(!got.contains("неверно"));
    }

    #[test]
    fn empty_args_are_usage_errors() {
        let root = Path::new(".");
        assert!(matches!(
            read_section(&serde_json::json!({"path": "", "heading": "x"}), root),
            Err(ToolError::Usage(_))
        ));
        assert!(matches!(
            read_section(&serde_json::json!({"path": "a.md", "heading": ""}), root),
            Err(ToolError::Usage(_))
        ));
    }

    #[test]
    fn schemas_only_for_granted_tools() {
        assert!(assist_tool_schemas(&[]).is_empty());
        let one = assist_tool_schemas(&["GetCurrentTime".to_string()]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "assist");
        assert_eq!(one[0].1, "GetCurrentTime");
        // схема без required: timezone опционален (контракт TS-сервера)
        assert!(one[0].2["inputSchema"].get("required").is_none());

        let rs = assist_tool_schemas(&["ReadSection".to_string()]);
        assert_eq!(rs[0].2["inputSchema"]["required"][0], "path");
        assert_eq!(rs[0].2["inputSchema"]["required"][1], "heading");
    }

    #[test]
    fn is_assist_tool_matches_exact_names() {
        assert!(is_assist_tool("GetCurrentTime"));
        assert!(is_assist_tool("ReadSection"));
        assert!(!is_assist_tool("get_current_time"));
        assert!(!is_assist_tool("WebFetch"));
    }

    #[test]
    fn tokenize_splits_on_underscore_and_dash() {
        assert_eq!(tokenize("inner_contour-9"), vec!["inner", "contour", "9"]);
        assert!(tokenize("__").is_empty());
    }
}
