//! Реестр возможностей (PRP 261128_0153 §B1): снимок `Capabilities` при старте
//! приложения. Каждый [`CapabilityId`] получает явный вердикт — пропустить
//! вариант нельзя (реестр строится по `CapabilityId::ALL`).
//!
//! Пробники — СУЩЕСТВУЮЩИЕ SSOT-резолверы (§0.7, без дублей):
//! llama → `llamacpp_installer::has_any_installed`, LibreOffice →
//! `excel::soffice_for_tools`, node/ffmpeg → `find_on_path`, deno →
//! `find_runtime_installed` (find-only, без скачивания), media →
//! `sdcpp_installer::has_any_installed`, mesh/rig → `mesh_gen_core`
//! `engine_dir_early`/`rig_dir_early` + наличие exe.

use platform_contract::capability::{Capability, CapabilityId, CapabilityRegistry, ReasonCode};
use std::sync::{OnceLock, RwLock};
use tauri::AppHandle;

/// &'static внутрь RwLock: prod кладёт Box::leak-нутый снимок; тесты (cfg(test))
/// кладут синтетический — глобальный фильтр B2 читает через snapshot().
static REGISTRY: OnceLock<RwLock<Option<&'static CapabilityRegistry>>> = OnceLock::new();

fn lock() -> &'static RwLock<Option<&'static CapabilityRegistry>> {
    REGISTRY.get_or_init(|| RwLock::new(None))
}

/// Строит снимок и кладёт в глобальный реестr. Вызывается один раз в setup().
pub fn init(app: &AppHandle) -> &'static CapabilityRegistry {
    let reg: &'static CapabilityRegistry = Box::leak(Box::new(build_registry(app)));
    let missing = reg.unavailable_ids();
    log::info!(
        "[capabilities] снимок: {}/{} доступно; недоступны: {:?}",
        CapabilityId::ALL.len() - missing.len(),
        CapabilityId::ALL.len(),
        missing
    );
    *lock().write().unwrap_or_else(|e| e.into_inner()) = Some(reg);
    reg
}

/// Чистая сборка (доступна тестам): probe-функция по каждому id.
pub fn build_registry(app: &AppHandle) -> CapabilityRegistry {
    CapabilityRegistry::build(|id| probe(id, app))
}

/// Доступ к снимку после init (команда get_capabilities, фильтр B2, B3-B4).
pub fn snapshot() -> Option<&'static CapabilityRegistry> {
    // Option<&'static T> — Copy: копируем его наружу мимо guard'а чтения.
    *lock().read().unwrap_or_else(|e| e.into_inner())
}

/// ТОЛЬКО тесты: подменить глобальный снимок синтетическим.
#[cfg(test)]
pub fn set_test_registry(reg: &'static CapabilityRegistry) {
    *lock().write().unwrap_or_else(|e| e.into_inner()) = Some(reg);
}

/// ТОЛЬКО тесты: all-available снимок, единожды. cargo test гоняет тесты
/// параллельно — все вызывающие получают один и тот же leaked-реестр
/// (OnceLock гарантирует, что запись завершится до возврата).
#[cfg(test)]
pub fn test_all_available_registry() -> &'static CapabilityRegistry {
    static REG: OnceLock<&'static CapabilityRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let reg: &'static CapabilityRegistry =
            Box::leak(Box::new(CapabilityRegistry::build(|_| Capability::Available)));
        set_test_registry(reg);
        reg
    })
}

fn unavailable(reason: ReasonCode, hint: impl Into<String>) -> Capability {
    Capability::Unavailable {
        reason,
        hint: hint.into(),
    }
}

fn probe(id: CapabilityId, app: &AppHandle) -> Capability {
    match id {
        #[cfg(not(mobile))]
        CapabilityId::LocalInference => {
            let engine_dir = crate::infra::get_engine_dir(app);
            if crate::infra::llamacpp_installer::has_any_installed(&engine_dir) {
                Capability::Available
            } else {
                unavailable(
                    ReasonCode::NotInstalled,
                    "Движок llama.cpp не установлен — локальный инференс недоступен до установки",
                )
            }
        }
        #[cfg(mobile)]
        CapabilityId::LocalInference => unavailable(
            ReasonCode::PlatformUnsupported,
            "Локальный инференс llama.cpp недоступен на Android в этой сборке",
        ),
        CapabilityId::NvmlGpu => probe_nvml(),
        CapabilityId::Vulkan => unavailable(
            ReasonCode::NotProbed,
            "Vulkan при старте не проверяется — бекенд (CUDA/Vulkan) движок выбирает сам при запуске",
        ),
        CapabilityId::Ffmpeg => match crate::domain::coding_bench::evaluator::find_on_path("ffmpeg")
        {
            Some(_) => Capability::Available,
            None => unavailable(
                ReasonCode::NotInstalled,
                "FFmpeg не найден в PATH — установите ffmpeg (видео/медиа-конвертация)",
            ),
        },
        #[cfg(not(mobile))]
        CapabilityId::Ytdlp => {
            if crate::infra::tools::youtube::engine_dir().is_dir() {
                Capability::Available
            } else {
                unavailable(
                    ReasonCode::NotInstalled,
                    "Движок yt-dlp не установлен — установите в разделе «Движки»",
                )
            }
        }
        #[cfg(mobile)]
        CapabilityId::Ytdlp => unavailable(
            ReasonCode::PlatformUnsupported,
            "yt-dlp недоступен на Android в этой сборке",
        ),
        CapabilityId::LibreOffice => {
            match crate::infra::tools::excel::soffice_for_tools() {
                Some(_) => Capability::Available,
                None => unavailable(
                    ReasonCode::NotInstalled,
                    "LibreOffice не найден — пересчёт формул и PDF недоступны; установите LibreOffice или укажите путь в Настройках",
                ),
            }
        }
        CapabilityId::NodeRuntime => {
            match crate::domain::coding_bench::evaluator::find_on_path("node") {
                Some(_) => Capability::Available,
                None => unavailable(
                    ReasonCode::NotInstalled,
                    "node не найден в PATH (9Router выпилен 21.12.2026 — потребителя node больше нет)",
                ),
            }
        }
        // Наш Gateway: на Android встроен в приложение (G2), на desktop
        // запускается плагином как отдельный процесс. Роутер доступен на обеих
        // платформах — в отличие от `NodeRuntime`, это разные роутеры.
        CapabilityId::CloudGateway => Capability::Available,
        CapabilityId::DenoRuntime => {
            match crate::domain::orchestrator::runtime::find_runtime_installed("deno") {
                Some(_) => Capability::Available,
                None => unavailable(
                    ReasonCode::NotInstalled,
                    "deno не найден — нужен только стенду замеров LLM (coding_bench); \
                     графовый путь и MCP его больше не используют",
                ),
            }
        }
        #[cfg(not(mobile))]
        CapabilityId::MeshGen => {
            let dir = plugin_mesh_engine::engine::config::engine_dir_early();
            let server = dir.join("trellis-server.exe");
            if server.is_file() {
                Capability::Available
            } else {
                unavailable(
                    ReasonCode::NotInstalled,
                    "Движок 3D-генерации не установлен — установите в разделе «Движки»",
                )
            }
        }
        #[cfg(mobile)]
        CapabilityId::MeshGen => unavailable(
            ReasonCode::PlatformUnsupported,
            "3D-генерация недоступна на Android в этой сборке",
        ),
        #[cfg(not(mobile))]
        CapabilityId::MediaGen => {
            let dir = plugin_media_gen_engine::engine::config::engine_dir_early();
            if plugin_media_gen_engine::engine::sdcpp_installer::has_any_installed(&dir) {
                Capability::Available
            } else {
                unavailable(
                    ReasonCode::NotInstalled,
                    "Движок изображений не установлен — установите в разделе «Движки»",
                )
            }
        }
        #[cfg(mobile)]
        CapabilityId::MediaGen => unavailable(
            ReasonCode::PlatformUnsupported,
            "Генерация изображений недоступна на Android в этой сборке",
        ),
        #[cfg(not(mobile))]
        CapabilityId::Rigging => {
            let cli = plugin_mesh_engine::engine::rigging::cli_path(
                &plugin_mesh_engine::engine::config::rig_dir_early(),
            );
            if cli.is_file() {
                Capability::Available
            } else {
                unavailable(
                    ReasonCode::NotInstalled,
                    "Риггинг (skintokens) не установлен — установка в разделе «Движки» → 3D",
                )
            }
        }
        #[cfg(mobile)]
        CapabilityId::Rigging => unavailable(
            ReasonCode::PlatformUnsupported,
            "Риггинг недоступен на Android в этой сборке",
        ),
        CapabilityId::Diag | CapabilityId::Updater | CapabilityId::ShellExec => {
            probe_desktop_only(id)
        }
    }
}

/// NVML — только вне мобильных ОС (тот же target-гейт, что у депа в Cargo.toml,
/// A4.1); на Android/iOS пробник не компилируется — честный PlatformUnsupported.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn probe_nvml() -> Capability {
    match nvml_wrapper::Nvml::init() {
        Ok(_nvml) => Capability::Available,
        Err(_) => unavailable(
            ReasonCode::NoHardware,
            "NVML/NVIDIA недоступны — VRAM-замеры выключены",
        ),
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn probe_nvml() -> Capability {
    unavailable(ReasonCode::PlatformUnsupported, "NVML отсутствует на мобильных ОС")
}

/// Возможности, существующие только в настольной сборке.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn probe_desktop_only(_id: CapabilityId) -> Capability {
    Capability::Available
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn probe_desktop_only(id: CapabilityId) -> Capability {
    let what = match id {
        CapabilityId::Diag => "Диагностика ПК",
        CapabilityId::Updater => "Автообновление",
        CapabilityId::ShellExec => "Запуск внешних процессов",
        _ => "Эта возможность",
    };
    unavailable(
        ReasonCode::PlatformUnsupported,
        format!("{what} доступны только в настольной сборке"),
    )
}
