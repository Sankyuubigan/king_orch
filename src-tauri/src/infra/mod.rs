//! 🚪 Инфраструктурный слой — публичный контракт.
//! Доменный и API слои импортируют инфраструктуру ТОЛЬКО через этот фасад.
//!
//! ## Движок llama.cpp — переиспользуемый плагин (SSOT)
//! Вся движковая логика вынесена в `plugin-llama-engine` и доступна здесь
//! через glob: `crate::infra::llm::*`, `llamacpp_installer`, `process_util`,
//! `vram_estimate`, каталог моделей и т.д. Хост оставляет за собой полный
//! `AppConfig`, сессии, MCP, инструменты и пр.

pub mod capabilities;
pub mod config;
pub mod data_dir;
#[cfg(target_os = "android")]
pub mod mobile_assets;
pub mod engine_slot;
pub mod llm_backend;
pub mod event_bus;
pub mod messages;
pub mod paths;
pub mod session_manager;
pub mod storage;
pub mod plugins;
pub mod bin_downloader;
pub mod tools;
pub mod permissions;
pub mod system_proxy;
pub mod network_diagnostics;
pub mod session_logs;
// Входящее правило брандмауэра для LAN-выдачи профиля (перенос ПК→Android):
// без него Windows молча режет пакеты — QR рисуется, но телефон не достучится.
pub mod firewall;

// Движок llama.cpp — ядро llama-engine-core (SSOT, обе платформы, PRP
// 261128_0153 C3). Глоб-реэкспорт тенят явные `pub use`/`pub mod` хоста ниже
// (explicit item > glob import); фасад plugin-llama-engine desktop-only.
pub use llama_engine_core::engine::*;
// Замок image-бандла (F5, 29.10.26): домен собирает маркер `[АКТИВНЫЙ БОНДЛ]`
// из этого SSOT (image_models_catalog.json + app_config.json) только через
// эту дверь — прямых обращений домена к крейту плагина быть не должно.
// SSOT — ядро media-gen-core (C4, PRP 261128_0153): pure-типы без Tauri,
// кросс-платформенные; фасад плагина desktop-only и не участвует.
pub use media_gen_core::engine::models_catalog::{
    bundle_by_name, default_bundle_entry, ImageBundleEntry, RefEditMode,
};
pub use media_gen_core::engine::{bundle_dir_early, load_image_config_early};

// Хелпер хоста (setup): папка движка `<exe>/llamacpp` (или из конфига).
// Фасад плагина — desktop-only (C3): на мобильных движка нет (C4 Unavailable).
#[cfg(not(mobile))]
pub use plugin_llama_engine::get_engine_dir;
/// Мобильная заглушка (C4): движка llama.cpp на Android нет — отдаём
/// детерминированно пустой путь, чтобы все читающие его гейты
/// (`has_any_installed`) честно отвечали «движка нет».
#[cfg(mobile)]
pub fn get_engine_dir(_app: &tauri::AppHandle) -> std::path::PathBuf {
    std::env::temp_dir().join("king_orch_android_no_engine")
}

// ─── Публичные типы ───
pub use config::{AppConfig, SamplingPresets, TabState};
pub use llm_backend::{
    CloudEndpoint, LlmEngine, is_cloud_cancelled_error,
    is_cloud_empty_stream_error, is_cloud_in_stream_error,
    is_cloud_retryable_transport_error, is_cloud_timeout_error,
    is_cloud_truncated_error,
};
pub use messages::{
    llm_history, message_phase,
    push_report, ChatAttachment, ChatMessage, SubCall, ToolCallInfo,
};
pub use session_manager::{ChatSession, SessionMeta};

// ─── Публичные функции ───
pub use config::{
    load_config, load_config_early, save_config, load_sampling_presets,
    set_engine_dirs,
    find_agents_dir, find_agents_dir_early, find_coding_tests_dir,
    cleanup_stale_bundled_resources, runtime_layout, RuntimeLayout,
};
pub use session_manager::{get_session, get_sessions, save_session, delete_session, rename_session, open_session_folder, reveal_path};
pub use permissions::{PermissionApprover, GrantDecision, global_approver};
pub use session_logs::{init_session_logs, set_current_session, sanitize_filename_token};
pub use tools::{Tool, ToolCtx, ToolError, WriteOutside};
pub use tools::tool_required_capabilities;
// Media-семейство тулов — desktop-only (C3, PRP 261128_0153): на Android нет
// движков sd.cpp/ffmpeg/trellis/skintokens и NVML. Реестр артефактов сессии —
// платформо-нейтральный (tools::artifacts): ToolCtx.image_artifacts и excel-путь
// живут на обеих платформах. Excel и websearch — кросс-платформенные тула.
pub use tools::artifacts::ImageArtifactRegistry;
#[cfg(not(mobile))]
pub use tools::media::{attach_saved_images_from_sub_calls, execute_image_tool, image_tool_schemas};
#[cfg(not(mobile))]
pub use tools::mesh::{attach_saved_meshes_from_sub_calls, execute_mesh_tool, mesh_tool_schemas};
#[cfg(not(mobile))]
pub use tools::rig::{
    attach_saved_rigged_meshes_from_sub_calls, execute_rig_tool, rig_tool_schemas,
};
#[cfg(not(mobile))]
pub use tools::video::{
    attach_saved_videos_from_sub_calls, execute_video_tool, video_image_gate_error,
    video_tool_schemas,
};
pub use tools::excel::{
    attach_saved_excel_from_sub_calls, execute_excel_tool, excel_tool_schemas, is_excel_tool,
};
#[cfg(not(mobile))]
pub use tools::ffmpeg::{execute_ffmpeg_tool, ffmpeg_tool_schemas, is_ffmpeg_tool};
#[cfg(not(mobile))]
pub use tools::diag::{
    attach_saved_diag_from_sub_calls, diag_tool_schemas, execute_diag_tool, is_diag_tool,
};
pub use tools::websearch::{execute_web_tool, is_web_tool, web_tool_schemas};
// Кросс-платформенные (только сеть): работают и на Android — нативная замена
// MCP-серверов github/academic/youtube/knowledge.
pub use tools::research::{execute_research_tool, is_research_tool, research_tool_schemas};
// Вспомогательные тулы (время, чтение секций markdown) — нативная замена
// MCP-серверов time.ts / markdown_section_reader.ts. Кросс-платформенные.
pub use tools::assist::{assist_tool_schemas, execute_assist_tool, is_assist_tool};
// Тулы чтения веб-страниц (WebFetch/батч/статьи/README) — нативная замена
// MCP-сервера docs_fetcher.ts, с SSRF-гардом на каждом хопе. Кросс-платформенные.
pub use tools::fetch::{execute_fetch_tool, fetch_tool_schemas, is_fetch_tool};
// Браузерные тулы (Chrome/CDP) — нативная замена MCP browser.ts. Desktop-only:
// на Android исполняемого Chrome для спавна нет.
#[cfg(not(mobile))]
pub use tools::browser::{browser_tool_schemas, execute_browser_tool, is_browser_tool};
#[cfg(not(mobile))]
pub use tools::youtube::{execute_youtube_tool, is_youtube_tool, youtube_tool_schemas};
#[cfg(not(mobile))]
pub use tools::refmod::{execute_refmod_tool, refmod_tool_schemas, is_refmod_tool};

// ─── Мобильные честные заглушки media-семейства (C4, PRP 261128_0153) ───
// На Android движков sd.cpp/trellis/skintokens/ffmpeg/yt-dlp и NVML нет,
// поэтому: схемы пусты (агент физически не получит тул), execute — честный
// Err через существующий путь ToolError (§0.7 — новых механизмов нет),
// attach_* — no-op (артефактов не бывает), is_*_tool — false. Сигнатуры
// идентичны десктопным — вызовные сайты домена не гейтятся вовсе.
#[cfg(mobile)]
pub fn image_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn video_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn mesh_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn rig_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn ffmpeg_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn refmod_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn diag_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn youtube_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}

// ─── Мобильные заглушки браузерных тулов ───
// Chrome-процесс на Android не запускается (нет исполняемого бинаря, платформа
// запрещает exec из каталога приложения) → схем нет, исполнение — честный
// отказ существующим путём ToolError, is_* — false (ветки недостижимы).
#[cfg(mobile)]
pub fn browser_tool_schemas(_agent_tools: &[String]) -> Vec<(String, String, serde_json::Value)> {
    Vec::new()
}
#[cfg(mobile)]
pub fn is_browser_tool(_name: &str) -> bool {
    false
}
#[cfg(mobile)]
pub fn execute_browser_tool(
    _name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
) -> Option<Result<String, tools::ToolError>> {
    None
}

#[cfg(mobile)]
fn mobile_tool_unavailable(name: &str) -> tools::ToolError {
    tools::ToolError::NotFound(format!(
        "Тул «{name}» недоступен на этой платформе (Android) — движок генерации не поддерживается"
    ))
}

#[cfg(mobile)]
pub fn execute_image_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
    _attachments: &[ChatAttachment],
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_video_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
    _attachments: &[ChatAttachment],
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_mesh_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
    _attachments: &[ChatAttachment],
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_rig_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
    _attachments: &[ChatAttachment],
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_refmod_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
    _attachments: &[ChatAttachment],
    _audio_attachments: &[ChatAttachment],
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_ffmpeg_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
    _allowed_source_paths: &[String],
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_youtube_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}
#[cfg(mobile)]
pub fn execute_diag_tool(
    name: &str,
    _args: &serde_json::Value,
    _ctx: &tools::ToolCtx,
) -> Option<Result<String, tools::ToolError>> {
    Some(Err(mobile_tool_unavailable(name)))
}

#[cfg(mobile)]
pub fn is_ffmpeg_tool(_name: &str) -> bool {
    false
}
#[cfg(mobile)]
pub fn is_youtube_tool(_name: &str) -> bool {
    false
}
#[cfg(mobile)]
pub fn is_refmod_tool(_name: &str) -> bool {
    false
}
#[cfg(mobile)]
pub fn is_diag_tool(_name: &str) -> bool {
    false
}

#[cfg(mobile)]
pub fn video_image_gate_error(
    _image_usage: Option<&str>,
    _has_source_image_ids: bool,
    _has_current_attachments: bool,
) -> Option<String> {
    None
}

#[cfg(mobile)]
pub fn attach_saved_images_from_sub_calls(
    _message: &mut ChatMessage,
    _sub_calls: &[SubCall],
    _registry: &ImageArtifactRegistry,
) -> Result<usize, String> {
    Ok(0)
}
#[cfg(mobile)]
pub fn attach_saved_videos_from_sub_calls(
    _message: &mut ChatMessage,
    _sub_calls: &[SubCall],
    _registry: &ImageArtifactRegistry,
) -> Result<usize, String> {
    Ok(0)
}
#[cfg(mobile)]
pub fn attach_saved_meshes_from_sub_calls(
    _message: &mut ChatMessage,
    _sub_calls: &[SubCall],
    _registry: &ImageArtifactRegistry,
) -> Result<usize, String> {
    Ok(0)
}
#[cfg(mobile)]
pub fn attach_saved_rigged_meshes_from_sub_calls(
    _message: &mut ChatMessage,
    _sub_calls: &[SubCall],
    _registry: &ImageArtifactRegistry,
) -> Result<usize, String> {
    Ok(0)
}
#[cfg(mobile)]
pub fn attach_saved_diag_from_sub_calls(
    _message: &mut ChatMessage,
    _sub_calls: &[SubCall],
) -> Result<usize, String> {
    Ok(0)
}