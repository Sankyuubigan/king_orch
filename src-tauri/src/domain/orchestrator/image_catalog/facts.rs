//! Bundle-факты активного бандла и блочные билдеры меди-промпта.
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::*;
use crate::domain::agent_manager::AgentProfile;

/// Агент потребляет каталог изображений (нужен список `hist_*` / `req_*` id
/// вложений сессии). SSOT для ранее размножившегося условия, где у апскейлера
/// каталог не появлялся вовсе (`tool == "edit_image"` ×6: orchestrator/mod.rs
/// ×4, api/chat.rs ×2 — см. tasks/21.10.26 …md §1.1). `generate_video` тоже:
/// без каталога видео-агент подбирал ID вслепую по имени файла (сессия
/// 1793324737511 — попытка 2 из 3 ушла на «Неизвестный source_image_id»).
pub fn agent_consumes_image_catalog(agent: &AgentProfile) -> bool {
    agent.tools.iter().any(|tool| {
        tool == "edit_image" || tool == "upscale_image" || tool == "generate_video"
    })
}

/// Агент получает маркер активного бандла (`[АКТИВНЫЙ БОНДЛ]`) — гейт
/// image-тулов, БЕЗ `generate_video`. FLUX (01.11.26): генератор
/// (`generate_image`) каталог изображений не читает, но с третьей базой
/// (flux) выбор LoRA-стека обязан опираться на ФАКТ активного бандла, а не
/// на угадывание по тексту запроса. Каталог-агентам (`edit_image` /
/// `upscale_image`) маркер идёт как раньше — вместе с каталогом;
/// generate-only агенту — БЕЗ блока каталога (`media_prompt_block("",
/// marker)` — тест `media_prompt_block_marker_alone_without_catalog`).
pub fn agent_receives_bundle_marker(agent: &AgentProfile) -> bool {
    agent
        .tools
        .iter()
        .any(|tool| tool == "generate_image" || tool == "edit_image" || tool == "upscale_image")
}

/// Факты активного бандла в момент вызова: текущий конфиг хоста (`app_config.
/// json`) + папка бандлов. `None` — маркера в промпте не будет (fail-soft).
pub fn active_image_bundle_facts() -> Option<ActiveBundleFacts> {
    let cfg = crate::infra::load_image_config_early();
    marker_facts_from_selection(
        cfg.selected_bundle.as_deref(),
        &crate::infra::bundle_dir_early(),
    )
}

/// Маркер активного бандла (F5) — текст `[АКТИВНЫЙ БОНДЛ]` для системного
/// промпта меди-агента. Точка вызова: сборка системного промпта меди-агента (
/// `orchestrator::run_agent_node`) и превью промпта (`api/chat.rs`).
#[allow(dead_code)] // док называет точки вызова, которых в коде уже нет — на вырост
pub fn active_image_bundle_marker() -> Option<String> {
    active_image_bundle_facts().map(|facts| facts.marker)
}

/// Сборка меди-блока системного промпта (та же точка, где строился каталог
/// изображений): каталог `[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]` + маркер `[АКТИВНЫЙ БОНДЛ]`
/// СРАЗУ ПОСЛЕ каталога. Порядок частей зафиксирован тестами. Пустые части
/// не порождают пустых разделов.
pub(crate) fn media_prompt_block(catalog: &str, marker: Option<&str>) -> String {
    let mut block = String::new();
    if !catalog.is_empty() {
        block.push_str(catalog);
    }
    if let Some(marker) = marker {
        if !block.is_empty() {
            block.push_str("\n\n");
        }
        block.push_str(marker);
    }
    block
}

/// Документация активной базы (`[ВЕТКА БАЗЫ]`) — правила адресации
/// референсов и LoRA-стемы КОНКРЕТНОГО стека, `agents/<BRANCH_DOCS_REL>/
/// <base>.md`. Инжектится хостом только для активной базы (§00.2): выбор
/// ветки делает код, а не модель — чужие базы в контексте агента физически
/// отсутствуют, смешение веток структурно невозможно. Fail-soft: файла нет —
/// блока нет (агент живёт по общим правилам), причина — в логе.
pub fn branch_doc_block(base: &str) -> Option<String> {
    branch_doc_block_from(&crate::infra::find_agents_dir_early(), base)
}

/// ЕДИНЫЙ сборщик меди-блока системного промпта — SSOT для оркестратора
/// (`run_agent_node`) и превью (`api/chat.rs`): превью показывает ровно тот
/// промпт, который получит модель. Порядок частей: каталог `[ДОСТУПНЫЕ
/// ИЗОБРАЖЕНИЯ]` → маркер `[АКТИВНЫЙ БОНДЛ]` → ветка `[ВЕТКА БАЗЫ]`.
/// Пустые части не порождают пустых разделов.
pub fn full_media_prompt_block(catalog: &str, facts: Option<&ActiveBundleFacts>) -> String {
    let mut block = media_prompt_block(catalog, facts.map(|item| item.marker.as_str()));
    if let Some(facts) = facts {
        if let Some(branch) = branch_doc_block(&facts.base) {
            if !block.is_empty() {
                block.push_str("\n\n");
            }
            block.push_str(&branch);
        }
    }
    block
}
