//! `get_capabilities` (PRP 261128_0153 §B1): снимок реестра возможностей
//! для UI (B4 — дизейбл + причина) и диагностических панелей.

use platform_contract::capability::{CapabilityId, CapabilityRegistry};

/// Платформа бинаря — compile-time факт, НЕ зависит от реестра/setup.
/// Команды invoke доступны с момента постройки приложения — гонка со стартом
/// структурно невозможна. SSOT — `infra::capabilities::current_platform`.
#[tauri::command]
pub fn get_platform() -> &'static str {
    crate::infra::capabilities::current_platform()
}

/// Полный снимок: для каждого id — вердикт + платформа (диагностика).
/// Async: дожидается построения реестра (watch ReadySignal, таймаут 30 с),
/// поэтому invoke на старте webview не может «не успеть» за setup.
#[tauri::command]
pub async fn get_capabilities() -> Result<serde_json::Value, String> {
    let reg = crate::infra::capabilities::wait_for_snapshot(
        crate::infra::capabilities::CAPABILITIES_WAIT_TIMEOUT,
    )
    .await?;
    Ok(serde_json::to_value(CapabilitySnapshotView::from_registry(reg))
        .map_err(|e| format!("сериализация реестра: {e}"))?)
}

/// JSON-вид снимка: список записей с человекочитаемыми полями (UI B4).
#[derive(serde::Serialize)]
pub struct CapabilityEntryView {
    pub id: CapabilityId,
    pub available: bool,
    /// `available` | `unavailable:<reason>` — машиночитаемый ключ (лог-конвенция).
    pub state: String,
    /// Подсказка «что сделать, чтобы стало доступно» (только для недоступных).
    pub hint: Option<String>,
}

#[derive(serde::Serialize)]
pub struct CapabilitySnapshotView {
    /// `"android" | "desktop"` — диагностическое поле снимка; маркер UI
    /// `body.platform-mobile` берётся из `get_platform` (compile-time SSOT).
    pub platform: &'static str,
    pub capabilities: Vec<CapabilityEntryView>,
}

impl CapabilitySnapshotView {
    pub fn from_registry(reg: &CapabilityRegistry) -> Self {
        Self {
            platform: crate::infra::capabilities::current_platform(),
            capabilities: reg
                .iter()
                .map(|(id, cap)| CapabilityEntryView {
                    id,
                    available: cap.is_available(),
                    state: cap.log_key(),
                    hint: match cap {
                        platform_contract::capability::Capability::Available => None,
                        platform_contract::capability::Capability::Unavailable { hint, .. } => {
                            Some(hint.clone())
                        }
                    },
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use platform_contract::capability::{Capability, ReasonCode};

    #[test]
    fn snapshot_view_serializes_hints_for_unavailable() {
        let reg = CapabilityRegistry::build(|id| match id {
            CapabilityId::Ffmpeg => Capability::Unavailable {
                reason: ReasonCode::NotInstalled,
                hint: "нет ffmpeg".into(),
            },
            _ => Capability::Available,
        });
        let view = CapabilitySnapshotView::from_registry(&reg);
        let json = serde_json::to_value(&view).expect("serialize");
        assert_eq!(json["platform"], crate::infra::capabilities::current_platform());
        let caps = json["capabilities"].as_array().expect("array");
        assert_eq!(caps.len(), CapabilityId::ALL.len());
        let ffmpeg = caps
            .iter()
            .find(|c| c["id"] == "ffmpeg")
            .expect("ffmpeg entry");
        assert_eq!(ffmpeg["available"], false);
        assert_eq!(ffmpeg["state"], "unavailable:not_installed");
        assert_eq!(ffmpeg["hint"], "нет ffmpeg");
        // Доступная запись — hint отсутствует.
        let diag = caps.iter().find(|c| c["id"] == "diag").expect("diag entry");
        assert_eq!(diag["available"], true);
        assert!(diag["hint"].is_null());
    }

    #[test]
    fn get_platform_returns_compile_time_platform() {
        let expected = if cfg!(target_os = "android") {
            "android"
        } else {
            "desktop"
        };
        assert_eq!(get_platform(), expected);
        assert_eq!(get_platform(), crate::infra::capabilities::CURRENT_PLATFORM);
    }
}
