use tauri::AppHandle;

use crate::domain;
use crate::infra;

/// Полный каталог entry points: `.md` агенты + YAML-графы, БЕЗ фильтрации по
/// видимости. Что показывать пользователю — решает `agent_visibility` в конфиге
/// (выбирается в Настройках → «Агенты в чате»).
#[tauri::command]
pub fn get_agents(app: AppHandle) -> Vec<domain::AgentEntry> {
    let agents_dir = infra::find_agents_dir(&app);
    let dir_exists = agents_dir.exists();
    let dir_is_dir = agents_dir.is_dir();
    log::warn!(
        "[agents] Поиск entry points: path='{}' exists={} is_dir={}",
        agents_dir.display(),
        dir_exists,
        dir_is_dir
    );
    let entries = domain::load_entry_points(&agents_dir);
    let graphs = entries.iter().filter(|e| e.entry_type == "workflow").count();
    let agents = entries.len().saturating_sub(graphs);
    if entries.is_empty() {
        log::warn!(
            "[agents] Entry points не найдены: path='{}' exists={} is_dir={}. Проверьте материализацию bundled-ресурсов и содержимое каталога.",
            agents_dir.display(),
            dir_exists,
            dir_is_dir
        );
    } else {
        log::warn!(
            "[agents] Загружено entry points: {} (графов: {}, агентов: {}), path='{}'",
            entries.len(),
            graphs,
            agents,
            agents_dir.display()
        );
    }
    entries
}
