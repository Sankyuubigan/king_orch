use serde::Serialize;
use std::fs;
use std::path::Path;

use crate::domain::{
    analyze_workflow_fidelity, collect_inject_response_diagnostics, resolve_entry,
    separate_top_level_fields, EdgeDef, FactsFile, GraphDiagnostic, GroupDef, NodeDef,
    WorkflowConfig, WorkflowDef,
};

/// Workflow со включённым file_stem + team
///
/// Поля здесь — это РОВНО тот контракт, который редактор обязан вернуть обратно при
/// сохранении (`save_workflow` сериализует `WorkflowDef` поверх файла). Поле, забытое
/// в этом контракте, молча теряется при первом же сохранении из визуального редактора.
#[derive(Debug, Clone, Serialize)]
pub struct GraphWorkflowDef {
    pub team: String,
    pub name: String,
    pub file_stem: String,
    pub config: Option<WorkflowConfig>,
    pub entry: Option<String>,
    /// Видимость графа в каталоге «Доступные агенты»: отсутствие поля = `true`.
    pub visible: bool,
    /// Режим исполнения: `detailed` (по умолчанию) | `fused`.
    pub strategy: Option<String>,
    /// Группы нод (рамки на холсте + инструкции фьюжинга).
    pub groups: Vec<GroupDef>,
    pub nodes: Vec<NodeDef>,
    pub edges: Vec<EdgeDef>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GraphWorkflowReadResult {
    pub workflow: GraphWorkflowDef,
    pub diagnostics: Vec<GraphDiagnostic>,
}

/// Загружает один YAML-файл workflow по полному пути
#[tauri::command]
pub fn read_workflow_file(path: String) -> Result<GraphWorkflowReadResult, String> {
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Ошибка чтения файла {}: {}", path, e))?;
    let file_stem = Path::new(&path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let source: serde_yaml::Value = serde_yaml::from_str(&content)
        .map_err(|e| format!("Ошибка парсинга YAML: {}", e))?;
    let mut wf: WorkflowDef = serde_yaml::from_value(source.clone())
        .map_err(|e| format!("Ошибка парсинга YAML: {}", e))?;
    let diagnostics = analyze_workflow_fidelity(&source, &wf)?;
    wf.file_stem = file_stem.clone();

    // Если facts пуст, но указан facts_file — загружаем факты для отображения во фронтенде
    if let Some(ref mut config) = wf.config {
        if config.facts.is_empty() {
            if let Some(ref facts_file) = config.facts_file {
                let workflow_dir = Path::new(&path).parent().unwrap_or(Path::new("."));
                let ext_path = workflow_dir.join(facts_file);
                if let Ok(content) = fs::read_to_string(&ext_path) {
                    if let Ok(ext) = serde_yaml::from_str::<FactsFile>(&content) {
                        config.facts = ext.facts;
                    }
                }
            }
        }
    }

    Ok(GraphWorkflowReadResult {
        workflow: GraphWorkflowDef {
            team: String::new(),
            name: wf.name,
            file_stem,
            config: wf.config,
            entry: wf.entry,
            visible: wf.visible,
            strategy: wf.strategy,
            groups: wf.groups,
            nodes: wf.nodes,
            edges: wf.edges,
        },
        diagnostics,
    })
}

/// Сохраняет workflow в указанный файл (полный путь)
#[tauri::command]
pub fn save_workflow(
    app: tauri::AppHandle,
    path: String,
    mut workflow: WorkflowDef,
) -> Result<(), String> {
    let _ = &app;

    // Факты не должны дублироваться в workflow YAML — они живут в отдельном facts.yaml
    if let Some(ref config) = workflow.config {
        if config.facts_file.is_some() {
            if let Some(ref mut cfg) = workflow.config {
                cfg.facts = Vec::new();
            }
        }
    }

    let yaml_str = serde_yaml::to_string(&workflow)
        .map_err(|e| format!("Ошибка сериализации YAML: {}", e))?;
    // Нативный вывод serde_yaml уже валиден и корректно round-trip'ится
    // (блочный sequence-айтем на отступе ключа — легален по спеке YAML).
    // НКАКИХ строковых трансформеров отступов: они были источником
    // коррупции (сдвигали вложенные последовательности под неверного
    // родителя). Только безопасная косметика — пустые строки между
    // полями верхнего уровня (не влияет на парсинг).
    let yaml_final = separate_top_level_fields(&yaml_str);

    // Валидация: сгенерированный YAML должен обратно парситься.
    // Если нет — файл НЕ записываем (иначе данные потеряются).
    let reparsed: WorkflowDef = serde_yaml::from_str(&yaml_final)
        .map_err(|e| format!("❌ Сгенерированный YAML невалиден, файл НЕ сохранён: {}", e))?;

    // Точка входа проверяется ДО записи, а не при следующей загрузке.
    // Иначе редактор мог сохранить граф, который `load_workflows` отбросит с
    // ошибкой, и пользователь обнаружил бы это через исчезновение агента из
    // списка, а не через отказ сохранения с внятным текстом.
    resolve_entry(&reparsed).map_err(|e| format!("❌ {}", e))?;

    // Мёртвые связи `inject_response` (frontend-агент в списке инжекта) — отказ
    // записи по той же причине: `load_workflows` такой граф не загрузит, и
    // пользователь потерял бы агента молча. Ошибка называется ДО записи (27.11.2026).
    let inject_violations = collect_inject_response_diagnostics(&reparsed);
    if !inject_violations.is_empty() {
        return Err(format!(
            "❌ Граф не сохранён — мёртвые связи inject_response: {}",
            inject_violations
                .iter()
                .map(|d| format!("{} — {}", d.location, d.message))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    // Ссылки на агентов (`agent`, `inject_response_required`, `required`,
    // `fused_agent`) — ДО записи: `load_workflows` такой граф отбросит, и
    // пользователь потерял бы агента молча. До 01.12.2026 `required` не
    // проверялся нигде (16 сломанных ссылок в двух боевых графах).
    let agents_dir = crate::infra::find_agents_dir(&app);
    if let Ok(agents) = crate::domain::load_agents(&agents_dir) {
        let ref_violations =
            crate::domain::workflow_engine::ref_check::collect_ref_diagnostics(&reparsed, &agents);
        if !ref_violations.is_empty() {
            return Err(format!(
                "❌ Граф не сохранён — неразрешённые ссылки на агентов: {}",
                ref_violations
                    .iter()
                    .map(|d| format!("{} — {}", d.location, d.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
    }

    // `signal_router` без `default` с непокрытым enum поля сигнала — отказ
    // записи по той же причине: такой граф `load_workflows` не загрузит, и
    // пользователь потерял бы агента молча. Окружение сигналов берётся от папки
    // сохраняемого файла — сам граф распарсен из строки (19.12.2026).
    let router_violations =
        crate::domain::workflow_engine::signal_router_check::collect_signal_router_diagnostics_at(
            &reparsed,
            std::path::Path::new(&path),
        );
    if !router_violations.is_empty() {
        return Err(format!(
            "❌ Граф не сохранён — signal_router без default не покрывает значения поля сигнала: {}",
            router_violations
                .iter()
                .map(|d| format!("{} — {}", d.location, d.message))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    fs::write(&path, &yaml_final)
        .map_err(|e| format!("Ошибка записи файла {}: {}", path, e))?;
    // Записали workflow в каталог agents/ — кэш каталога (domain::catalog_cache,
    // читается get_prompt_preview) больше не отражает диск: инвалидируем явно,
    // не дожидаясь TTL 3 сек (01.11.26).
    crate::domain::invalidate_catalog_cache();
    Ok(())
}
