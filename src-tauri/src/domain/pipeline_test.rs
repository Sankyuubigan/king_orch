use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::infra::{ChatMessage, LlmEngine, SubCall};
use crate::domain::agent_manager::{load_agents, AgentProfile};
use crate::domain::orchestrator::agent_run::run_chat_prep::{build_workflow_context, prepare_turn_history};
use crate::domain::workflow_engine::author_key::AuthorKey;
use crate::domain::workflow_engine::{parse_workflow_file, run_workflow, WorkflowDef, WorkflowRunner};
use crate::domain::workflow_engine::context::WorkflowContext;
use crate::domain::workflow_engine::parser::load_workflows;
use crate::domain::StreamMeta;

// ─── Типы ───

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationRules {
    pub workflow_name: String,
    pub model_path: String,
    #[serde(default = "default_timeout")]
    pub timeout_sec: u64,
    pub source_file: String,
    pub target_path: String,
    /// Опциональный файл-план (e.g. plan.md) из fixture-папки, который
    /// копируется в `.agents_workspace/task.md` перед запуском пайплайна «Кодер».
    #[serde(default)]
    pub plan_file: Option<String>,
    /// Куда копировать plan_file (по умолчанию None — план не копируется).
    #[serde(default)]
    pub plan_target: Option<String>,
    #[serde(default)]
    pub workflow_file: Option<String>,
    #[serde(default)]
    pub expected_signals: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub result_file: Option<String>,
    pub levels: ValidationLevels,
}

fn default_timeout() -> u64 { 600 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationLevels {
    pub structure: StructureLevel,
    pub file_change: FileChangeLevel,
    pub functional: FunctionalLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructureLevel {
    pub required_agents: Vec<String>,
    pub forbidden_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChangeLevel {
    pub must_contain: Vec<String>,
    pub must_not_contain: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionalLevel {
    pub run_cmd: String,
    pub expected_stdout_contains: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineTestDef {
    pub id: String,
    pub dir: PathBuf,
    pub task_prompt: String,
    /// Ходы диалога — реплики пользователя по порядку. Один элемент (содержимое
    /// task-файла) — классический одиночный ход; несколько — fixture `turns.md`
    /// (блоки `===== USER TURN N =====`): история между ходами носится как в чате.
    #[serde(default)]
    pub turns: Vec<String>,
    pub validation: ValidationRules,
    pub source_file_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LevelResult {
    pub passed: bool,
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineTestResult {
    pub test_id: String,
    pub model_name: String,
    pub workflow_name: String,
    pub duration_ms: u64,
    pub level1_structure: LevelResult,
    pub level2_file: LevelResult,
    pub level3_functional: LevelResult,
    pub overall_passed: bool,
    pub messages: Vec<AgentMessage>,
    pub report_path: Option<String>,
    /// Число ходов диалога (fixture `turns.md`; 1 — классический одиночный ход).
    #[serde(default = "default_turn_count")]
    pub turn_count: usize,
    /// Дамп диалога в формате файла сессии (`report_dialog_<ts>.json` в папке
    /// fixture): `messages[]` с `id`/`type`/`author` — тот же формат читают
    /// скрипты разбора сессий чата.
    #[serde(default)]
    pub dialog_path: Option<String>,
    /// Пиковое ОЗУ процессов llama-server за прогон, МБ (None — замер не вёлся, например в CLI).
    #[serde(default)]
    pub ram_peak_mb: Option<f64>,
    /// Пиковая занятая VRAM GPU за прогон, МБ (device-level NVML — вся GPU, не только наша модель).
    #[serde(default)]
    pub vram_peak_mb: Option<f64>,
    /// VRAM Δ: пик минус база до запуска движка — сравнимая между моделями величина.
    #[serde(default)]
    pub vram_delta_mb: Option<f64>,
}

fn default_turn_count() -> usize { 1 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMessage {
    pub author: String,
    pub content_preview: String,
    /// Полный текст сообщения — без него причина смены траектории вердикта
    /// (обрез черновика потолком размышления / недетерминизм движка)
    /// недоказуема по отчёту: превью в 300 символов теряет хвост черновика.
    #[serde(default)]
    pub content_full: String,
    pub msg_type: String,
    /// Размышления агента (reasoning-канал движка — тела слотов валидатора).
    /// Без них причина «весь-true» недоказуема по отчёту: тела слотов
    /// отличают «плохое суждение по нормальному разбору» от «мусора в размышлении».
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_full: Option<String>,
    /// Номер хода диалога, в котором появилось сообщение (с 1).
    #[serde(default = "default_turn_count")]
    pub turn: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineTestInfo {
    pub id: String,
    pub workflow_name: String,
    pub model_path: String,
    pub source_file: String,
    pub timeout_sec: u64,
}

// ─── Загрузка fixture-папок ───

pub fn find_fixtures_dir(project_root: &Path) -> PathBuf {
    project_root.join("test_cases").join("fixtures")
}

pub fn load_pipeline_tests(project_root: &Path) -> Result<Vec<PipelineTestDef>, String> {
    let fixtures_dir = find_fixtures_dir(project_root);
    if !fixtures_dir.exists() {
        return Err(format!("Папка fixtures не найдена: {}", fixtures_dir.display()));
    }

    let mut tests = Vec::new();
    let entries = std::fs::read_dir(&fixtures_dir)
        .map_err(|e| format!("Ошибка чтения {}: {}", fixtures_dir.display(), e))?;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        match load_dir_tests(&path) {
            Ok(mut defs) => tests.append(&mut defs),
            Err(e) => {
                eprintln!("⚠️ Пропуск fixture {}: {}", path.display(), e);
            }
        }
    }

    tests.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(tests)
}

/// Загружает все тесты из fixture-папки.
/// Поддерживает два режима:
/// - классический: `task.md` + `validation.json` → один тест с id = имя папки;
/// - мульти-кейс: `task<N>.md` + `validation<N>.json` → по тесту на пару,
///   id = `<имя папки>::task<N>` (промты и эталоны в таких файлах фиксированы).
pub fn load_dir_tests(dir: &Path) -> Result<Vec<PipelineTestDef>, String> {
    let legacy_task = dir.join("task.md");
    let legacy_val = dir.join("validation.json");
    if legacy_task.exists() && legacy_val.exists() {
        return Ok(vec![load_test_files(
            dir,
            dir.file_name().and_then(|n| n.to_str()).unwrap_or("unknown").to_string(),
            &legacy_task,
            &legacy_val,
        )?]);
    }

    let mut validation_files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("Ошибка чтения {}: {}", dir.display(), e))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_file()
                && p.extension().map_or(false, |e| e == "json")
                && p.file_stem().and_then(|s| s.to_str())
                    .map_or(false, |s| s.starts_with("validation"))
        })
        .collect();
    validation_files.sort();

    if validation_files.is_empty() {
        return Err(format!(
            "В {} нет ни validation.json, ни validation<N>.json",
            dir.display()
        ));
    }

    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("unknown");
    let mut defs = Vec::new();
    for val_path in validation_files {
        let stem = val_path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        let suffix = stem.trim_start_matches("validation");
        let task_path = dir.join(format!("task{}.md", suffix));
        if !task_path.exists() {
            return Err(format!("Для {} не найден {}", val_path.display(), task_path.display()));
        }
        let id = if suffix.is_empty() {
            folder.to_string()
        } else {
            format!("{}::task{}", folder, suffix)
        };
        defs.push(load_test_files(dir, id, &task_path, &val_path)?);
    }
    Ok(defs)
}

fn load_test_files(
    dir: &Path,
    id: String,
    task_path: &Path,
    validation_path: &Path,
) -> Result<PipelineTestDef, String> {
    // Читаем task
    if !task_path.exists() {
        return Err(format!("{} не найден в {}", task_path.display(), dir.display()));
    }
    let task_prompt = std::fs::read_to_string(task_path)
        .map_err(|e| format!("Ошибка чтения {}: {}", task_path.display(), e))?;

    // Читаем validation
    if !validation_path.exists() {
        return Err(format!("{} не найден в {}", validation_path.display(), dir.display()));
    }
    let validation_str = std::fs::read_to_string(validation_path)
        .map_err(|e| format!("Ошибка чтения {}: {}", validation_path.display(), e))?;
    let validation: ValidationRules = serde_json::from_str(&validation_str)
        .map_err(|e| format!("Ошибка парсинга {}: {}", validation_path.display(), e))?;

    // Читаем исходный файл
    let source_path = dir.join(&validation.source_file);
    if !source_path.exists() {
        return Err(format!("Исходный файл {} не найден", validation.source_file));
    }
    let source_file_content = std::fs::read_to_string(&source_path)
        .map_err(|e| format!("Ошибка чтения {}: {}", source_path.display(), e))?;

    // Многоходовый диалог: `turns.md` (у мульти-кейса — `turns<N>.md` с тем же
    // суффиксом, что `task<N>.md`). Нет файла — один ход из task-файла.
    let task_suffix = task_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("task")
        .trim_start_matches("task");
    let turns_path = dir.join(format!("turns{task_suffix}.md"));
    let turns = if turns_path.exists() {
        let raw = std::fs::read_to_string(&turns_path)
            .map_err(|e| format!("Ошибка чтения {}: {}", turns_path.display(), e))?;
        let turns = parse_turns(&raw).map_err(|e| format!("{}: {}", turns_path.display(), e))?;
        // Первый ход `turns.md` — тот же текст, что task-файл (его показывает
        // вкладка тестов): расхождение означало бы, что прогон идёт не по тому
        // промпту, который видит автор кейса.
        if turns.first().is_some_and(|first| first != task_prompt.trim()) {
            return Err(format!(
                "{}: первый ход отличается от {}",
                turns_path.display(),
                task_path.display()
            ));
        }
        turns
    } else {
        vec![task_prompt.clone()]
    };

    Ok(PipelineTestDef {
        id,
        dir: dir.to_path_buf(),
        task_prompt,
        turns,
        validation,
        source_file_content,
    })
}

/// Разбирает `turns.md`: блоки реплик пользователя с заголовками
/// `===== USER TURN N =====`. Текст до первого заголовка — примечание к кейсу
/// (игнорируется). Файл без заголовков и пустой блок — ошибка: молча
/// подставленный пустый ход исказил бы диалог, а отчёт показал бы «норму».
fn parse_turns(raw: &str) -> Result<Vec<String>, String> {
    let mut blocks: Vec<String> = Vec::new();
    for line in raw.lines() {
        if is_turn_header(line) {
            blocks.push(String::new());
            continue;
        }
        match blocks.last_mut() {
            Some(block) => {
                if !block.is_empty() {
                    block.push('\n');
                }
                block.push_str(line);
            }
            // Примечание к кейсу до первого заголовка.
            None => {}
        }
    }
    if blocks.is_empty() {
        return Err("нет блоков `===== USER TURN N =====`".to_string());
    }
    let turns: Vec<String> = blocks.iter().map(|b| b.trim().to_string()).collect();
    if let Some(index) = turns.iter().position(String::is_empty) {
        return Err(format!("пустой блок хода №{}", index + 1));
    }
    Ok(turns)
}

fn is_turn_header(line: &str) -> bool {
    line.trim()
        .strip_prefix("=====")
        .and_then(|rest| rest.strip_suffix("====="))
        .is_some_and(|inner| inner.trim_start().starts_with("USER TURN"))
}

/// Реплика юзера как запись сессии — та же, что кладёт в историю чат
/// (`controllers/chat.ts` `commitUserMessage`: `message`/`user`, без id — id
/// ставит подготовка хода).
fn user_turn_message(text: &str) -> ChatMessage {
    ChatMessage {
        id: None,
        msg_type: "message".to_string(),
        content: text.to_string(),
        sub_calls: None,
        author: Some("user".to_string()),
        model: None,
        time_sec: None,
        attachments: None,
        phase: None,
        author_name: None,
    }
}


pub fn get_pipeline_test_infos(project_root: &Path) -> Result<Vec<PipelineTestInfo>, String> {
    let tests = load_pipeline_tests(project_root)?;
    Ok(tests.into_iter().map(|t| PipelineTestInfo {
        id: t.id,
        workflow_name: t.validation.workflow_name,
        model_path: t.validation.model_path,
        source_file: t.validation.source_file,
        timeout_sec: t.validation.timeout_sec,
    }).collect())
}

// ─── Запуск pipeline test ───

pub fn run_pipeline_test(
    test: &PipelineTestDef,
    engine: &LlmEngine,
    agents_dir: &Path,
    project_root: &Path,
    log_cb: impl Fn(String) + Clone + Send + Sync + 'static,
    status_cb: impl Fn(String, u8) + Clone + Send + Sync + 'static,
) -> Result<PipelineTestResult, String> {
    let start = Instant::now();
    let model_name = Path::new(&test.validation.model_path)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    status_cb(format!("Загрузка агентов и workflow..."), 0);

    let agents = load_agents(agents_dir)
        .map_err(|e| format!("Ошибка загрузки агентов: {}", e))?;

    let custom_wf_path = if let Some(wf_file) = &test.validation.workflow_file {
        Some(test.dir.join(wf_file))
    } else if test.dir.join("workflow.yaml").exists() {
        Some(test.dir.join("workflow.yaml"))
    } else {
        None
    };

    let workflows_owned: Vec<WorkflowDef> = if let Some(path) = custom_wf_path {
        vec![parse_workflow_file(&path)
            .map_err(|e| format!("Ошибка загрузки локального workflow {}: {}", path.display(), e))?]
    } else {
        load_workflows(agents_dir)
            .map_err(|e| format!("Ошибка загрузки workflow: {}", e))?
    };
    let workflow: &WorkflowDef = workflows_owned
        .iter()
        .find(|w| w.name == test.validation.workflow_name)
        .or_else(|| workflows_owned.first())
        .ok_or_else(|| format!("Workflow '{}' не найден", test.validation.workflow_name))?;

    // Копируем исходный файл в .agents_workspace
    let target_dir = project_root.join(
        Path::new(&test.validation.target_path).parent().unwrap_or(Path::new("."))
    );
    std::fs::create_dir_all(&target_dir)
        .map_err(|e| format!("Ошибка создания {}: {}", target_dir.display(), e))?;
    let target_file = project_root.join(&test.validation.target_path);
    std::fs::write(&target_file, &test.source_file_content)
        .map_err(|e| format!("Ошибка записи {}: {}", target_file.display(), e))?;

    // Копируем план (если указан) в plan_target — для пайплайна «Кодер»
    if let (Some(plan_file), Some(plan_target)) = (&test.validation.plan_file, &test.validation.plan_target) {
        let plan_src = test.dir.join(plan_file);
        let plan_content = std::fs::read_to_string(&plan_src)
            .map_err(|e| format!("Ошибка чтения плана {}: {}", plan_src.display(), e))?;
        let plan_path = project_root.join(plan_target);
        if let Some(parent) = plan_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Ошибка создания {}: {}", parent.display(), e))?;
        }
        std::fs::write(&plan_path, &plan_content)
            .map_err(|e| format!("Ошибка записи плана {}: {}", plan_path.display(), e))?;
    }

    status_cb(format!("Запуск workflow '{}'...", test.validation.workflow_name), 10);

    // Настраиваем движок
    let grammars_dir = crate::domain::orchestrator::grammar::resolve_grammars_dir(agents_dir, Some(workflow));
    let bins_dir = project_root.join("src-tauri").join("bin");
    let sampling_presets = crate::infra::load_sampling_presets(project_root);
    let app_config = crate::infra::config::load_config_early();
    let model_params = app_config
        .model_params
        .get(&test.validation.model_path)
        .cloned()
        .unwrap_or_default();
    let max_gen_tokens = app_config.max_gen_tokens as usize;

    // 🔐 Тест-харнесс: LLM в тесте НЕ должен писать в корень репозитория — во время
    // прогонов модель плодила мусорные файлы (напр. `.session_store.py`), т.к. для
    // workflow «Кодер» (`write_root: workdir`) зона записи здесь раскрывалась на весь
    // проект. Авто-зона записи ограничена `.agents_workspace`, вне — жёсткий запрет.
    // Боевое приложение не затронуто: там write_root берётся из конфига workflow и
    // рабочей директории чата (orchestrator/mod.rs). Все fixture-папки целятся в
    // `.agents_workspace/...`, поэтому валидация L2/L3 этим не ломается.
    let write_root = project_root.join(".agents_workspace");
    let write_outside = crate::infra::WriteOutside::Deny;
    // Кейс-файлы custom-тулов (психо кейсы): боевой путь пишет их в appdata
    // пользователя — тест не должен трогать хранилище владельца. Системный %TEMP%
    // для артефактов прогона тоже не место (AGENTS §0.4) — пишем в temp проекта.
    let tool_write_dir = project_root.join("temp").join("pipeline_test_tool_outputs");
    let _ = std::fs::create_dir_all(&tool_write_dir);

    // Хранилище сессии диалога. Каждый ход готовится как ход чата: реплика юзера
    // уже лежит в истории (`commitUserMessage`), хранилище и свежая история — SSOT с
    // `run_chat` (`prepare_turn_history`), контекст — тот же сборщик каталогов.
    // После хода сессия = все сообщения контекста (так фронтенд принимает ответ).
    let mut session: Vec<ChatMessage> = Vec::new();
    let mut messages: Vec<AgentMessage> = Vec::new();
    let mut last_ctx: Option<WorkflowContext> = None;
    let mut workflow_result: Result<String, (String, Vec<ChatMessage>)> = Ok(String::new());
    let turn_total = test.turns.len();

    for (turn_index, turn_text) in test.turns.iter().enumerate() {
        status_cb(
            format!(
                "Ход {}/{}: запуск workflow '{}'...",
                turn_index + 1, turn_total, test.validation.workflow_name
            ),
            10,
        );
        session.push(user_turn_message(turn_text));
        let turn = prepare_turn_history(&session);
        session = turn.store;
        let session_len_before = session.len();
        let turn_number = turn_index + 1;

        // Вложения хода — из сессии, как в чате (`RequestMedia::build`): каталоги
        // графа (`{{ json_files }}` и др.) строятся по тому, что лежит в истории.
        let request_media = std::sync::Arc::new(crate::domain::orchestrator::RequestMedia::build(
            &[],
            &session,
        ));

        // Runner, счётчик id и sub_calls — свои на ход (в чате fresh runner на ход).
        let (result, ctx, messages_of_turn) = {
            let mut msg_counter = turn.msg_counter;
            let mut turn_sub_calls: Vec<SubCall> = Vec::new();
            let (result, ctx, new_messages) = {
                let mut runner = WorkflowRunner {
                    engine,
                    agents: &agents,
                    workflows: &workflows_owned,
                    log_cb: log_cb.clone(),
                    status_cb: status_cb.clone(),
                    subcall_cb: |_: &SubCall| {},
                    max_gen_tokens,
                    model_params: &model_params,
                    format_type: "Auto",
                    cancel_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    bins_dir: &bins_dir,
                    grammars_dir: &grammars_dir,
                    agents_dir: &agents_dir,
                    all_sub_calls: &mut turn_sub_calls,
                    msg_counter: &mut msg_counter,
                    stream_meta: std::sync::Arc::new(std::sync::Mutex::new(StreamMeta::default())),
                    sampling_presets: &sampling_presets,
                    prompt_log: None,
                    session_id: format!("pipeline_test_{}", test.id.replace("::", "__")),
                    workspace_root: project_root.to_path_buf(),
                    write_root: write_root.clone(),
                    request_media: request_media.clone(),
                    image_artifacts: std::sync::Arc::new(crate::infra::ImageArtifactRegistry::new()),
                    write_outside,
                    tool_write_dir: tool_write_dir.clone(),
                };

                let mut ctx = build_workflow_context(
                    turn_text.clone(), &session, &turn.recent, &request_media,
                );
                let result = run_workflow(workflow, &mut ctx, &mut runner);
                // Сообщения хода — хвост контекста (контекст несёт всю сессию + новое).
                let new_messages: Vec<ChatMessage> = ctx.messages[session_len_before..].to_vec();
                (result, ctx, new_messages)
            };

            // Размышления узлов — из SubCall.thinking (мост reasoning-канала в
            // оркестраторе); без них тела слотов валидатора в отчёт не попадают.
            let reasoning_by_author: std::collections::HashMap<&str, &str> = turn_sub_calls
                .iter()
                .filter_map(|s| {
                    s.thinking
                        .as_ref()
                        .filter(|t| !t.trim().is_empty())
                        .map(|t| (s.agent_name.as_str(), t.as_str()))
                })
                .collect();
            let messages_of_turn: Vec<AgentMessage> = new_messages
                .iter()
                .map(|m| agent_message(m, &reasoning_by_author, turn_number))
                .collect();
            (result, ctx, messages_of_turn)
        };

        session = ctx.messages.clone();
        last_ctx = Some(ctx);
        messages.extend(messages_of_turn);
        workflow_result = result;
        if workflow_result.is_err() {
            // Сбой хода ломает диалог: дальше мерять нечего (в чате юзер увидел бы
            // системное сообщение об ошибке и сам решил бы, продолжать ли).
            break;
        }
    }
    let duration_ms = start.elapsed().as_millis() as u64;

    // Дамп диалога (формат файла сессии) — артефакт для скриптов разбора. Пишется
    // ДО валидации: сбой проверки не должен терять доказательства прогона.
    let dialog_path = write_dialog_dump(test, &test.validation.model_path, &session);
    if let Some(path) = &dialog_path {
        log_cb(format!("Дамп диалога: {}", path));
    }

    status_cb("Валидация результатов...".to_string(), 80);

    let ctx = last_ctx.ok_or_else(|| format!("У теста '{}' нет ходов диалога", test.id))?;
    // Сигналы — последние по всему диалогу (значение позднего хода перекрывает раннее).
    let signals = collect_latest_signals(&session)?;
    if let Some(result_file) = &test.validation.result_file {
        let result_path = project_root.join(result_file);
        if let Some(parent) = result_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Ошибка создания {}: {}", parent.display(), e))?;
        }
        let result = serde_json::json!({
            "test_id": test.id,
            "workflow_name": test.validation.workflow_name,
            "model_path": test.validation.model_path,
            "signals": signals,
        });
        std::fs::write(&result_path, serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?)
            .map_err(|e| format!("Ошибка записи {}: {}", result_path.display(), e))?;
    }

    let mut level1 = validate_structure(
        &workflow_result,
        &ctx,
        &test.validation.levels.structure,
        &agents,
        workflow.team.as_deref(),
    );
    let signal_validation = validate_expected_signals(&signals, &test.validation.expected_signals);
    level1.passed = level1.passed && signal_validation.passed;
    level1.details.extend(signal_validation.details);

    // Уровень 2: Файл
    let level2 = validate_file_change(project_root, &test.validation);

    // Уровень 3: Functional
    let level3 = if level2.passed {
        validate_functional(project_root, &test.validation.levels.functional)
    } else {
        LevelResult {
            passed: false,
            details: vec!["Пропущен: Уровень 2 не пройден".to_string()],
        }
    };

    let overall_passed = level1.passed && level2.passed && level3.passed;

    // Генерируем отчёт
    let report_path = generate_report(
        test, &model_name, duration_ms,
        &level1, &level2, &level3,
        overall_passed, &messages,
    );

    status_cb(if overall_passed { "Тест пройден".to_string() } else { "Тест НЕ пройден".to_string() }, 100);

    Ok(PipelineTestResult {
        test_id: test.id.clone(),
        model_name,
        workflow_name: test.validation.workflow_name.clone(),
        duration_ms,
        level1_structure: level1,
        level2_file: level2,
        level3_functional: level3,
        overall_passed,
        messages,
        report_path,
        turn_count: turn_total,
        dialog_path,
        // Замер памяти ведёт хост (api/test.rs) вокруг вызова; в CLI-прогоне остаётся None.
        ram_peak_mb: None,
        vram_peak_mb: None,
        vram_delta_mb: None,
    })
}

/// Сообщение хода для отчёта; размышления — из SubCall.thinking этого хода.
///
/// `pub(crate)`: единственный сборщик канала размышлений отчёта — его же
/// использует тест кастомного промпта (`api::test`), раньше логика была
/// продублирована.
pub(crate) fn agent_message(
    m: &ChatMessage,
    reasoning_by_author: &std::collections::HashMap<&str, &str>,
    turn: usize,
) -> AgentMessage {
    AgentMessage {
        author: m.author.clone().unwrap_or_default(),
        content_preview: m.content.chars().take(300).collect(),
        content_full: m.content.clone(),
        msg_type: m.msg_type.clone(),
        // Тела-мысли сами являются reasoning (content == тело) — не дублируем
        // канал на них; reasoning_full несёт сообщение-результат (анализ ноды).
        // Приоритет — sub_calls самого сообщения: SubCall хранит display-name
        // (agent_name), а author сообщения — id агента, сверка по ключам
        // «Валидатор данных» vs «validator» не сходится (пустой канал 01.11.26).
        reasoning_full: m
            .sub_calls
            .as_ref()
            .and_then(|scs| {
                scs.iter()
                    .find_map(|s| s.thinking.as_ref().filter(|t| !t.trim().is_empty()))
            })
            .map(|t| t.to_string())
            .or_else(|| {
                m.author
                    .as_deref()
                    .and_then(|a| reasoning_by_author.get(a))
                    .map(|t| t.to_string())
            })
            .filter(|t| !(m.msg_type == "thought" && t.contains(m.content.trim()))),
        turn,
    }
}

/// Дамп диалога в формате файла сессии (`sessions/<id>.json`): тот же формат
/// читают скрипты разбора сессий чата — контрольные гейты меряются по нему тем же
/// кодом, что и по настоящему чату. Файл — рядом с отчётом, в папке fixture.
fn write_dialog_dump(test: &PipelineTestDef, model_path: &str, session: &[ChatMessage]) -> Option<String> {
    let path = test.dir.join(format!("report_dialog_{}.json", chrono_timestamp()));
    let dump = serde_json::json!({
        "id": format!("pipeline_test_{}", test.id),
        "model": model_path,
        "messages": session,
    });
    let text = serde_json::to_string_pretty(&dump).ok()?;
    std::fs::write(&path, text).ok()?;
    Some(path.display().to_string())
}

// ─── Валидация ───

/// Последние значения сигналов диалога: сигнал позднего хода перекрывает ранний.
fn collect_latest_signals(session: &[ChatMessage]) -> Result<BTreeMap<String, serde_json::Value>, String> {
    let mut signals = BTreeMap::new();
    for message in session.iter().filter(|message| message.msg_type == "signal") {
        let value = serde_json::from_str::<serde_json::Value>(&message.content)
            .map_err(|e| format!("Некорректный сигнал от '{}': {}", message.author.as_deref().unwrap_or("unknown"), e))?;
        let object = value.as_object().ok_or_else(|| {
            format!("Сигнал от '{}' не является JSON-объектом", message.author.as_deref().unwrap_or("unknown"))
        })?;
        for (key, value) in object {
            signals.insert(key.clone(), value.clone());
        }
    }
    Ok(signals)
}

fn validate_expected_signals(
    actual: &BTreeMap<String, serde_json::Value>,
    expected: &BTreeMap<String, serde_json::Value>,
) -> LevelResult {
    if expected.is_empty() {
        return LevelResult {
            passed: true,
            details: vec!["Ожидаемые сигналы не заданы".to_string()],
        };
    }
    let mut passed = true;
    let mut details = Vec::new();
    for (key, expected_value) in expected {
        match actual.get(key) {
            Some(actual_value) if actual_value == expected_value => {
                details.push(format!("✅ Сигнал '{}' совпал с эталоном", key));
            }
            Some(actual_value) => {
                details.push(format!(
                    "❌ Сигнал '{}': ожидалось {}, получено {}",
                    key, expected_value, actual_value
                ));
                passed = false;
            }
            None => {
                details.push(format!("❌ Сигнал '{}' не найден", key));
                passed = false;
            }
        }
    }
    LevelResult { passed, details }
}

fn validate_structure(
    workflow_result: &Result<String, (String, Vec<ChatMessage>)>,
    ctx: &WorkflowContext,
    rules: &StructureLevel,
    agents: &[AgentProfile],
    team: Option<&str>,
) -> LevelResult {
    let mut details = Vec::new();
    let mut passed = true;

    // Проверяем что workflow завершился OK
    match workflow_result {
        Ok(_) => details.push("✅ Workflow завершился OK".to_string()),
        Err((e, _)) => {
            details.push(format!("❌ Workflow упал: {}", e));
            passed = false;
        }
    }

    // Проверяем что есть сообщения
    if ctx.messages.is_empty() {
        details.push("❌ Нет сообщений в контексте".to_string());
        passed = false;
    } else {
        details.push(format!("✅ Сообщений в контексте: {}", ctx.messages.len()));
    }

    // Проверяем достигнутых агентов: ключ автора — через SSOT `AuthorKey` (в `ChatMessage.author`
    // лежит канон `agent.id`, в fixture — ссылка YAML, напр. `core_hypothesizer`).
    for required in &rules.required_agents {
        let key = AuthorKey::new(agents, team, required);
        if ctx.messages.iter().any(|m| key.matches(m.author.as_deref())) {
            details.push(format!("✅ Агент '{}' вызван", required));
        } else {
            details.push(format!("❌ Агент '{}' НЕ вызван", required));
            passed = false;
        }
    }

    // Проверяем запрещённые пути
    let full_path = ctx.messages.iter()
        .filter_map(|m| m.author.as_deref())
        .collect::<Vec<_>>()
        .join(" → ");

    for forbidden in &rules.forbidden_paths {
        if full_path.contains(forbidden) {
            details.push(format!("❌ Пайплайн прошёл через запрещённый узел '{}'", forbidden));
            passed = false;
        }
    }

    LevelResult { passed, details }
}

fn validate_file_change(project_root: &Path, validation: &ValidationRules) -> LevelResult {
    let mut details = Vec::new();
    let mut passed = true;

    let target_file = project_root.join(&validation.target_path);
    if !target_file.exists() {
        return LevelResult {
            passed: false,
            details: vec![format!("❌ Файл {} не существует", validation.target_path)],
        };
    }

    let content = match std::fs::read_to_string(&target_file) {
        Ok(c) => c,
        Err(e) => {
            return LevelResult {
                passed: false,
                details: vec![format!("❌ Ошибка чтения {}: {}", validation.target_path, e)],
            };
        }
    };

    // Проверяем must_contain
    for pattern in &validation.levels.file_change.must_contain {
        if content.contains(pattern) {
            details.push(format!("✅ Содержит: {}", pattern));
        } else {
            details.push(format!("❌ Не содержит: {}", pattern));
            passed = false;
        }
    }

    // Проверяем must_not_contain
    for pattern in &validation.levels.file_change.must_not_contain {
        if !content.contains(pattern) {
            details.push(format!("✅ Не содержит (баг исправлен): {}", pattern));
        } else {
            details.push(format!("❌ Всё ещё содержит (баг не исправлен): {}", pattern));
            passed = false;
        }
    }

    LevelResult { passed, details }
}

fn parse_cmdline(s: &str) -> Vec<String> {
    // Windows-style парсинг: пробел/таб разделяют аргументы вне двойных кавычек.
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in s.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            ' ' | '\t' if !in_quotes => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

fn validate_functional(project_root: &Path, rules: &FunctionalLevel) -> LevelResult {
    let mut details = Vec::new();

    // Запускаем напрямую, без cmd /C: иначе кавычки внутри run_cmd (например
    // findstr /C:"..." ) искажаются и команда перестаёт находить паттерн.
    let argv = parse_cmdline(&rules.run_cmd);
    if argv.is_empty() {
        return LevelResult {
            passed: false,
            details: vec!["❌ пустой run_cmd".to_string()],
        };
    }

    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(project_root);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let output = cmd.output();

    match output {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);

            if !out.status.success() {
                details.push(format!("❌ Код возврата: {:?}", out.status.code()));
                details.push(format!("   stdout: {}", stdout.chars().take(200).collect::<String>()));
                details.push(format!("   stderr: {}", stderr.chars().take(200).collect::<String>()));
                return LevelResult { passed: false, details };
            }

            if stdout.contains(&rules.expected_stdout_contains) {
                details.push(format!("✅ stdout содержит '{}'", rules.expected_stdout_contains));
                LevelResult { passed: true, details }
            } else {
                details.push(format!("❌ stdout НЕ содержит '{}'", rules.expected_stdout_contains));
                details.push(format!("   stdout: {}", stdout.chars().take(200).collect::<String>()));
                LevelResult { passed: false, details }
            }
        }
        Err(e) => {
            details.push(format!("❌ Ошибка запуска: {}", e));
            LevelResult { passed: false, details }
        }
    }
}

// ─── Генерация отчёта ───

fn generate_report(
    test: &PipelineTestDef,
    model_name: &str,
    duration_ms: u64,
    level1: &LevelResult,
    level2: &LevelResult,
    level3: &LevelResult,
    overall_passed: bool,
    messages: &[AgentMessage],
) -> Option<String> {
    let timestamp = chrono_timestamp();
    // Отчёт лежит в папке самого fixture. Путь, собранный из id, для dir-теста
    // содержал компонент `::` (id = `folder::taskN`) — такие отчёты молча не
    // писались.
    let report_path = test.dir.join(format!("report_{}.md", timestamp));

    let mut report = format!(
        "# Отчёт: {}\n\nДата: {}\nМодель: {}\nПайплайн: {}\nХодов: {}\nДлительность: {}s\nРезультат: {}\n\n",
        test.id, timestamp, model_name, test.validation.workflow_name, test.turns.len(),
        duration_ms / 1000,
        if overall_passed { "✅ ПРОЙДЕН" } else { "❌ НЕ ПРОЙДЕН" },
    );

    report.push_str("## Уровень 1: Структура\n");
    for d in &level1.details {
        report.push_str(&format!("{}\n", d));
    }
    report.push_str("\n## Уровень 2: Файл\n");
    for d in &level2.details {
        report.push_str(&format!("{}\n", d));
    }
    report.push_str("\n## Уровень 3: Functional\n");
    for d in &level3.details {
        report.push_str(&format!("{}\n", d));
    }

    report.push_str("\n## Сообщения агентов\n");
    let mut printed_turn = 0usize;
    for m in messages {
        if m.turn != printed_turn {
            printed_turn = m.turn;
            let user_turn: String = test
                .turns
                .get(m.turn.saturating_sub(1))
                .map(|t| t.replace('\r', " ").replace('\n', " "))
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            report.push_str(&format!("\n### Ход {}: юзер — {}\n", m.turn, user_turn));
        }
        if !m.author.is_empty() {
            report.push_str(&format!("\n#### [{}] {}\n{}\n", m.msg_type, m.author, m.content_preview));
        }
    }

    let _ = std::fs::write(&report_path, &report);
    Some(report_path.display().to_string())
}

fn chrono_timestamp() -> String {
    // Та же форма, что у отчётов хоста (`api/test.rs`: batch/custom/triage) —
    // локальное время. Прежняя «грубая» конвертация печатала в имени файла
    // месяц и день `01-01` любого года.
    chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
}

// ─── CLI-обёртка ───

#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
pub fn run_pipeline_test_cli(
    test_id: &str,
    model_path: &str,
    project_root: &Path,
) -> Result<PipelineTestResult, String> {
    let tests = load_pipeline_tests(project_root)?;
    let test_def = match tests.into_iter().find(|t| t.id == test_id) {
        Some(found) => found,
        None => {
            // `load_pipeline_tests` пропускает папку, которая не загрузилась;
            // для запуска по id молчаливый пропуск — это «не найден». Показываем
            // причину пропуска, а не заставляем искать её в stderr.
            let folder = test_id.split("::").next().unwrap_or(test_id);
            return Err(match load_dir_tests(&find_fixtures_dir(project_root).join(folder)) {
                Err(e) => format!("Тест '{}' не загружается: {}", test_id, e),
                Ok(_) => format!("Тест '{}' не найден в fixtures", test_id),
            });
        }
    };
    let agents_dir = project_root.join("agents");

    // Перезаписываем model_path из CLI-аргумента
    let mut test_def = test_def;
    test_def.validation.model_path = model_path.to_string();

    // Параметры движка — из конфига владельца, как в API-прогоне (`api/test.rs`):
    // с жёстким нулём бюджета мышления не-сигнальные агенты (сценовые) думают
    // иначе, и CLI мерил бы не то, что видит юзер в чате.
    let config = crate::infra::config::load_config_early();
    let engine_dir = cli_engine_dir(
        std::env::var_os("TEST_ENGINE_DIR").map(PathBuf::from),
        &config,
        crate::infra::llamacpp_installer::default_dir(&crate::infra::paths::engines_dir()),
    );

    let engine = LlmEngine::local(
        crate::infra::llm::LlamaEngine::new(
            &engine_dir, model_path, config.context_size, config.kv_quant_keys, config.kv_quant_values,
            config.reasoning_budget,
            &|msg| { eprintln!("[LOG] {}", msg); },
            |_| {},
        )
        .map_err(|e| format!("Ошибка запуска движка (папка {}): {}", engine_dir.display(), e))?,
    );

    run_pipeline_test(
        &test_def, &engine, &agents_dir, project_root,
        |msg| { eprintln!("[LOG] {}", msg); },
        |msg, pct| { eprintln!("[STATUS {}%] {}", pct, msg); },
    )
}

#[cfg(test)] // используется только тестами; в прод-сборку не компилируется
/// Папка движка для CLI-прогона. Раскладка тест-бинарника портативная (от `current_exe`)
/// — движка рядом с cargo-тестом нет, поэтому берём папку владельца: явный
/// `TEST_ENGINE_DIR` → `llamacpp_dir` конфига → `<data_dir>/llamacpp` → портативный
/// путь (ошибка запуска назовёт его). Кандидат обязан содержать `backends/` —
/// установленное ядро; путь без движка не подменяет рабочий.
fn cli_engine_dir(explicit: Option<PathBuf>, config: &crate::infra::AppConfig, fallback: PathBuf) -> PathBuf {
    explicit
        .into_iter()
        .chain(config.llamacpp_dir.clone().map(PathBuf::from))
        .chain(config.data_dir.as_deref().map(|d| Path::new(d).join("llamacpp")))
        .find(|p| p.join("backends").exists())
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Запуск любого fixture-теста по id из окружения (без хардкода кейсов в коде):
    ///   PIPELINE_TEST_ID=psychotherapist_validator_e1_e9::task1
    ///   TEST_MODEL_PATH=<путь к .gguf>
    #[test]
    #[ignore]
    fn pipeline_e2e_by_env() {
        let id = std::env::var("PIPELINE_TEST_ID")
            .expect("Задайте PIPELINE_TEST_ID (id теста из fixtures)");
        let model_path = std::env::var("TEST_MODEL_PATH")
            .expect("Задайте TEST_MODEL_PATH");
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();

        let result = run_pipeline_test_cli(&id, &model_path, project_root)
            .expect("pipeline test упал");

        println!(
            "[{}] ходов={} duration_ms={} passed={}\nreport: {:?}\ndialog: {:?}",
            id, result.turn_count, result.duration_ms, result.overall_passed,
            result.report_path, result.dialog_path
        );
        assert!(
            result.overall_passed,
            "pipeline test '{}' НЕ пройден: {:?}",
            id,
            result.level1_structure.details
        );
    }

    // ─── Многоходовый диалог: загрузка fixture и дамп (без LLM) ───

    /// Временная папка юнит-тестов загрузчика: `temp/` проекта (не системный
    /// %TEMP% — AGENTS §0.4), уникальна по pid, удаляется после теста.
    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("temp")
                .join("pipeline_test_units")
                .join(format!("{}_{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("temp/pipeline_test_units не создаётся");
            ScratchDir(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).expect("запись файла fixture");
    }

    const MINIMAL_VALIDATION: &str = r#"{
  "workflow_name": "Психотерапевт",
  "model_path": "model.gguf",
  "source_file": "source.txt",
  "target_path": ".agents_workspace/source.txt",
  "levels": {
    "structure": { "required_agents": [], "forbidden_paths": [] },
    "file_change": { "must_contain": [], "must_not_contain": [] },
    "functional": { "run_cmd": "", "expected_stdout_contains": "" }
  }
}"#;

    #[test]
    fn test_parse_turns_keeps_order_and_inner_newlines() {
        let raw = "Примечание к кейсу: синтетика.\n\n\
                   ===== USER TURN 1 =====\n  Первая реплика,\nв две строки.  \n\
                   ===== USER TURN 2 =====\nВторая\n\n\
                   ===== USER TURN 3 =====\n   Третья   \n";
        let turns = parse_turns(raw).expect("разбор turns-файла");
        assert_eq!(turns, vec!["Первая реплика,\nв две строки.", "Вторая", "Третья"]);
    }

    #[test]
    fn test_parse_turns_rejects_silent_empty_dialog() {
        let err = parse_turns("Только примечание без заголовков.").unwrap_err();
        assert!(err.contains("нет блоков"), "{}", err);
        let err = parse_turns("===== USER TURN 1 =====\n\n===== USER TURN 2 =====\nРеплика")
            .unwrap_err();
        assert!(err.contains("пустой блок хода №1"), "{}", err);
    }

    #[test]
    fn test_turn_header_is_strict() {
        assert!(is_turn_header("===== USER TURN 1 ====="));
        assert!(is_turn_header("  ===== USER TURN 12 =====  "));
        assert!(!is_turn_header("===== USER TURN 1"));
        assert!(!is_turn_header("===== SYSTEM ====="));
        assert!(!is_turn_header("Реплика: ===== USER TURN 1 ====="));
    }

    #[test]
    fn test_classic_fixture_loads_turns_file() {
        let scratch = ScratchDir::new("turns_classic");
        put(&scratch.0, "task.md", "Первый ход\n");
        put(
            &scratch.0,
            "turns.md",
            "===== USER TURN 1 =====\nПервый ход\n===== USER TURN 2 =====\nВторой ход\n",
        );
        put(&scratch.0, "validation.json", MINIMAL_VALIDATION);
        put(&scratch.0, "source.txt", "исходник\n");

        let defs = load_dir_tests(&scratch.0).expect("fixture должен загрузиться");
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].turns, vec!["Первый ход", "Второй ход"]);
        // task-файл не трогали: одиночный ход остаётся байт-в-байт как раньше.
        assert_eq!(defs[0].task_prompt, "Первый ход\n");
    }

    #[test]
    fn test_fixture_without_turns_file_keeps_single_turn_verbatim() {
        let scratch = ScratchDir::new("turns_absent");
        put(&scratch.0, "task.md", "  Одиночный ход  \n");
        put(&scratch.0, "validation.json", MINIMAL_VALIDATION);
        put(&scratch.0, "source.txt", "исходник\n");

        let defs = load_dir_tests(&scratch.0).expect("fixture должен загрузиться");
        assert_eq!(defs[0].turns, vec!["  Одиночный ход  \n".to_string()]);
    }

    #[test]
    fn test_turns_file_first_turn_must_match_task_file() {
        let scratch = ScratchDir::new("turns_mismatch");
        put(&scratch.0, "task.md", "Первый ход\n");
        put(&scratch.0, "turns.md", "===== USER TURN 1 =====\nДругой первый ход\n");
        put(&scratch.0, "validation.json", MINIMAL_VALIDATION);
        put(&scratch.0, "source.txt", "исходник\n");

        let err = load_dir_tests(&scratch.0).unwrap_err();
        assert!(err.contains("первый ход отличается"), "{}", err);
    }

    #[test]
    fn test_multi_case_fixture_maps_turns_suffix_to_task_suffix() {
        let scratch = ScratchDir::new("turns_multicase");
        put(&scratch.0, "task1.md", "Ход один");
        put(
            &scratch.0,
            "turns1.md",
            "===== USER TURN 1 =====\nХод один\n===== USER TURN 2 =====\nЕщё\n",
        );
        put(&scratch.0, "validation1.json", MINIMAL_VALIDATION);
        put(&scratch.0, "task2.md", "Соло ход");
        put(&scratch.0, "validation2.json", MINIMAL_VALIDATION);
        put(&scratch.0, "source.txt", "исходник\n");

        let defs = load_dir_tests(&scratch.0).expect("fixture должен загрузиться");
        assert_eq!(defs.len(), 2);
        let folder = scratch.0.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(defs[0].id, format!("{folder}::task1"));
        assert_eq!(defs[0].turns, vec!["Ход один", "Ещё"]);
        assert_eq!(defs[1].id, format!("{folder}::task2"));
        assert_eq!(defs[1].turns, vec!["Соло ход"]);
    }

    /// Инвариант всех реальных fixture: диалог непуст, а без `turns*.md` ход
    /// ровно один и совпадает с task-файлом.
    #[test]
    fn test_every_fixture_has_nonempty_dialog() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tests = load_pipeline_tests(project_root).expect("fixtures не загрузились");
        for t in &tests {
            assert!(!t.turns.is_empty(), "{}: нет ходов", t.id);
            for (index, turn) in t.turns.iter().enumerate() {
                assert!(!turn.trim().is_empty(), "{}: ход {} пуст", t.id, index + 1);
            }
            let suffix = t.id
                .split("::")
                .nth(1)
                .map(|case| case.trim_start_matches("task"))
                .unwrap_or("");
            if !t.dir.join(format!("turns{suffix}.md")).exists() {
                assert_eq!(t.turns, vec![t.task_prompt.clone()], "{}", t.id);
            }
        }
    }

    /// Дамп — файл в формате сессии: `messages[]` читаются обратно тем же типом.
    #[test]
    fn test_cli_engine_dir_takes_installed_folder_of_owner() {
        let scratch = ScratchDir::new("cli_engine_dir");
        let data = scratch.0.join("KingOrchData");
        let installed = data.join("llamacpp");
        std::fs::create_dir_all(installed.join("backends")).unwrap();
        let mut cfg = crate::infra::AppConfig::default();
        let fallback = PathBuf::from("fallback_engine_dir");
        // Без явного пути — <data_dir>/llamacpp владельца.
        cfg.data_dir = Some(data.to_string_lossy().to_string());
        assert_eq!(cli_engine_dir(None, &cfg, fallback.clone()), installed);
        // Явный путь с установленным движком выигрывает.
        let explicit = scratch.0.join("explicit");
        std::fs::create_dir_all(explicit.join("backends")).unwrap();
        assert_eq!(cli_engine_dir(Some(explicit.clone()), &cfg, fallback.clone()), explicit);
        // Явный путь без движка не подменяет рабочий.
        assert_eq!(
            cli_engine_dir(Some(scratch.0.join("empty")), &cfg, fallback.clone()),
            installed
        );
        // llamacpp_dir конфига — раньше <data_dir>/llamacpp.
        cfg.llamacpp_dir = Some(explicit.to_string_lossy().to_string());
        assert_eq!(cli_engine_dir(None, &cfg, fallback.clone()), explicit);
        // Ничего не установлено — портативный путь как есть (ошибка запуска назовёт его).
        cfg.llamacpp_dir = None;
        cfg.data_dir = None;
        assert_eq!(cli_engine_dir(None, &cfg, fallback.clone()), fallback);
    }

    #[test]
    fn test_dialog_dump_is_session_file_format() {
        let scratch = ScratchDir::new("dialog_dump");
        let def = PipelineTestDef {
            id: "folder::task1".to_string(),
            dir: scratch.0.clone(),
            task_prompt: "Ход".to_string(),
            turns: vec!["Ход".to_string()],
            validation: serde_json::from_str(MINIMAL_VALIDATION).unwrap(),
            source_file_content: String::new(),
        };
        let session = vec![
            user_turn_message("Ход"),
            ChatMessage {
                id: Some("msg_1".to_string()),
                msg_type: "signal".to_string(),
                content: "{\"next_step\":\"immerse\"}".to_string(),
                sub_calls: None,
                author: Some("core_hypothesizer".to_string()),
                model: None,
                time_sec: None,
                attachments: None,
                phase: None,
                author_name: None,
            },
        ];
        let path = write_dialog_dump(&def, "model.gguf", &session).expect("дамп не записан");
        assert!(path.contains("report_dialog_"), "{}", path);

        let text = std::fs::read_to_string(&path).unwrap();
        let dump: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(dump["id"], "pipeline_test_folder::task1");
        assert_eq!(dump["model"], "model.gguf");
        assert_eq!(dump["messages"][0]["type"], "message");
        assert_eq!(dump["messages"][0]["author"], "user");
        let restored: Vec<ChatMessage> = serde_json::from_value(dump["messages"].clone()).unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[1].author.as_deref(), Some("core_hypothesizer"));
        assert_eq!(restored[1].content, "{\"next_step\":\"immerse\"}");
    }

    #[test]
    fn test_load_coding_team_fixtures() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tests = load_pipeline_tests(project_root).expect("fixtures не загрузились");
        assert!(!tests.is_empty(), "нет fixture-папок");

        let t = tests.iter().find(|t| t.id == "coding_team_bugfix1")
            .expect("coding_team_bugfix1 не найден");
        assert_eq!(t.validation.workflow_name, "Аналитик кода");
        assert!(t.source_file_content.contains("range(len(data) - 1)"));
        assert!(!t.task_prompt.is_empty());
    }

    #[test]
    fn test_load_coding_team_bugfix2_fixture() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tests = load_pipeline_tests(project_root).expect("fixtures не загрузились");

        let t = tests.iter().find(|t| t.id == "coding_team_bugfix2")
            .expect("coding_team_bugfix2 не найден");
        assert_eq!(t.validation.workflow_name, "Аналитик кода");
        assert_eq!(t.validation.source_file, "session_store.py");
        assert!(t.source_file_content.contains("SessionStore._sessions"),
            "исходник должен содержать классовый доступ (признак архитектурного бага)");
        assert!(t.validation.plan_file.is_none(), "у аналитической фикстуры не должно быть плана");
        assert!(!t.task_prompt.is_empty());
    }

    #[test]
    fn test_load_coding_team_coder_fixture() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tests = load_pipeline_tests(project_root).expect("fixtures не загрузились");

        let t = tests.iter().find(|t| t.id == "coding_team_coder_apply1")
            .expect("coding_team_coder_apply1 не найден");
        assert_eq!(t.validation.workflow_name, "Кодер");
        assert_eq!(t.validation.plan_file.as_deref(), Some("plan.md"));
        assert_eq!(t.validation.plan_target.as_deref(), Some(".agents_workspace/task.md"));
        assert!(t.source_file_content.contains("SessionStore._sessions"));
        assert!(!t.task_prompt.is_empty());
    }

    #[test]
    #[ignore]
    fn test_coding_team_bugfix_e2e() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let model_path = std::env::var("TEST_MODEL_PATH")
            .unwrap_or_else(|_| "D:\\nn\\models\\llm\\uncen\\qwen3.8-9b\\Qwen3.8-9B-heretic-uncensored.i1-IQ4_NL.gguf".to_string());

        let result = run_pipeline_test_cli(
            "coding_team_bugfix1",
            &model_path,
            project_root,
        );

        // Диагностика
        match &result {
            Ok(r) => {
                eprintln!("=== RESULT ===");
                eprintln!("overall_passed: {}", r.overall_passed);
                eprintln!("level1: {} - {:?}", r.level1_structure.passed, r.level1_structure.details);
                eprintln!("level2: {} - {:?}", r.level2_file.passed, r.level2_file.details);
                eprintln!("level3: {} - {:?}", r.level3_functional.passed, r.level3_functional.details);
                eprintln!("report: {:?}", r.report_path);
                for m in &r.messages {
                    let preview: String = m.content_preview.chars().take(100).collect();
                    eprintln!("[{}] {}: {}", m.msg_type, m.author, preview);
                }
            }
            Err(e) => {
                eprintln!("=== ERROR: {} ===", e);
            }
        }

        let result = result.expect("pipeline test упал");
        assert!(result.overall_passed, "pipeline test НЕ пройден: {:?}", result.level1_structure.details);
    }

    #[test]
    #[ignore]
    fn test_coding_team_bugfix2_e2e() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let model_path = std::env::var("TEST_MODEL_PATH")
            .unwrap_or_else(|_| "D:\\nn\\models\\llm\\uncen\\qwen3.8-9b\\Qwen3.8-9B-heretic-uncensored.i1-IQ4_NL.gguf".to_string());

        let result = run_pipeline_test_cli(
            "coding_team_bugfix2",
            &model_path,
            project_root,
        );

        // Диагностика
        match &result {
            Ok(r) => {
                eprintln!("=== BUGFIX2 (Аналитик кода) RESULT ===");
                eprintln!("overall_passed: {}", r.overall_passed);
                eprintln!("level1: {} - {:?}", r.level1_structure.passed, r.level1_structure.details);
                eprintln!("level2: {} - {:?}", r.level2_file.passed, r.level2_file.details);
                eprintln!("level3: {} - {:?}", r.level3_functional.passed, r.level3_functional.details);
                eprintln!("report: {:?}", r.report_path);
                for m in &r.messages {
                    let preview: String = m.content_preview.chars().take(150).collect();
                    eprintln!("[{}] {}: {}", m.msg_type, m.author, preview);
                }
            }
            Err(e) => {
                eprintln!("=== ERROR: {} ===", e);
            }
        }

        let result = result.expect("pipeline test упал");
        assert!(result.overall_passed, "pipeline test НЕ пройден: {:?}", result.level1_structure.details);
    }

    #[test]
    #[ignore]
    fn test_coding_team_coder_apply_e2e() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let model_path = std::env::var("TEST_MODEL_PATH")
            .unwrap_or_else(|_| "D:\\nn\\models\\llm\\uncen\\qwen3.8-9b\\Qwen3.8-9B-heretic-uncensored.i1-IQ4_NL.gguf".to_string());

        let result = run_pipeline_test_cli(
            "coding_team_coder_apply1",
            &model_path,
            project_root,
        );

        // Диагностика
        match &result {
            Ok(r) => {
                eprintln!("=== CODER APPLY RESULT ===");
                eprintln!("overall_passed: {}", r.overall_passed);
                eprintln!("level1: {} - {:?}", r.level1_structure.passed, r.level1_structure.details);
                eprintln!("level2: {} - {:?}", r.level2_file.passed, r.level2_file.details);
                eprintln!("level3: {} - {:?}", r.level3_functional.passed, r.level3_functional.details);
                eprintln!("report: {:?}", r.report_path);
                for m in &r.messages {
                    let preview: String = m.content_preview.chars().take(150).collect();
                    eprintln!("[{}] {}: {}", m.msg_type, m.author, preview);
                }
                let fixed = project_root.join(".agents_workspace").join("test_task").join("session_store.py");
                if let Ok(content) = std::fs::read_to_string(&fixed) {
                    eprintln!("=== ИТОГОВЫЙ ФАЙЛ ===");
                    eprintln!("{}", content);
                }
            }
            Err(e) => {
                eprintln!("=== ERROR: {} ===", e);
            }
        }

        let result = result.expect("pipeline test упал");
        assert!(result.overall_passed, "pipeline test НЕ пройден: {:?}", result.level1_structure.details);
    }

    #[test]
    #[ignore]
    fn test_psychotherapist_back_pain_e2e() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let model_path = std::env::var("TEST_MODEL_PATH")
            .unwrap_or_else(|_| "D:\\nn\\models\\llm\\uncen\\qwen3.8-9b\\Qwen3.8-9B-heretic-uncensored.i1-IQ4_NL.gguf".to_string());

        let result = run_pipeline_test_cli(
            "psychotherapist_back_pain",
            &model_path,
            project_root,
        );

        match &result {
            Ok(r) => {
                eprintln!("=== PSYCHOTHERAPIST BACK PAIN RESULT ===");
                eprintln!("overall_passed: {}", r.overall_passed);
                eprintln!("level1: {} - {:?}", r.level1_structure.passed, r.level1_structure.details);
                eprintln!("report: {:?}", r.report_path);
                for m in &r.messages {
                    let preview: String = m.content_preview.chars().take(150).collect();
                    eprintln!("[{}] {}: {}", m.msg_type, m.author, preview);
                }
                // Проверяем что data_collector — последний активный агент (терминальный узел)
                let last_agent = r.messages.iter()
                    .filter(|m| m.msg_type == "message" && !m.author.is_empty())
                    .last();
                if let Some(msg) = last_agent {
                    eprintln!("Last agent message: {} - {}", msg.author, msg.content_preview.chars().take(100).collect::<String>());
                    assert_eq!(msg.author, "data_collector",
                        "Последний ответ должен быть от data_collector (терминальный узел)");
                } else {
                    panic!("Нет сообщений от агентов в контексте");
                }
            }
            Err(e) => {
                eprintln!("=== ERROR: {} ===", e);
            }
        }

        let result = result.expect("pipeline test упал");
        assert!(result.overall_passed, "pipeline test НЕ пройден: {:?}", result.level1_structure.details);
    }
}
