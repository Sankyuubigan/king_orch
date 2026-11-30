//! Единый реестр раскладки путей (Фаза A2, PRP 261128_0153 Android).
//!
//! Единственное место хоста, где легален `current_exe`, — ленивый фолбэк
//! реестра (портативная раскладка, прежнее поведение). Все сайты путей
//! спрашивают раскладку через этот модуль; на Android хост инициализирует
//! реестр AndroidPathLayout (Фаза C5) — сайты не меняются.

use platform_contract::{ArtifactKind, DesktopPathLayout, PathLayout};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

static LAYOUT: OnceLock<Arc<dyn PathLayout>> = OnceLock::new();

/// Инициализация при старте хоста (до первого обращения к путям). Повторный
/// вызов честно логируется и игнорируется (first-wins).
pub fn init(new_layout: Arc<dyn PathLayout>) {
    if LAYOUT.set(new_layout).is_ok() {
        log::info!(
            "[paths] раскладка инициализирована: {}",
            self::layout().mode_label()
        );
    } else {
        log::warn!("[paths] повторный init раскладки проигнорирован (first-wins)");
    }
}

/// Точка доступа для всех сайтов путей.
///
/// Desktop: ленивый фолбэк — портативная раскладка от `current_exe`, поэтому
/// тесты и ранние вызовы до `init()` не падают.
///
/// Android: ленивого фолбэка НЕТ by design. `current_exe()` там — `/system/bin`,
/// и OnceLock зафиксировал бы desktop-раскладку НАВСЕГДА, отвергнув затем
/// `init(AndroidPathLayout)` как «повторный» (first-wins). Доказанный регресс
/// 29.11.2026: агенты искались в `/system/bin/resources/<version>/agents` →
/// «Загружено entry points: 0» → «Агенты не выбраны», чат не запускался.
/// Поэтому на Android до `init()` — паника с причиной, а не молчаливо неверные
/// пути: отсутствие инициализации обязано быть громким, а не выглядеть рабочим.
pub fn layout() -> &'static Arc<dyn PathLayout> {
    LAYOUT.get_or_init(|| {
        #[cfg(mobile)]
        {
            panic!(
                "[paths] раскладка не инициализирована до первого обращения: \
                 на Android init(AndroidPathLayout) обязан выполняться в setup ДО \
                 любого пути (ленивый фолбэк от current_exe = /system/bin недопустим)"
            );
        }
        #[cfg(not(mobile))]
        {
            let l = platform_contract::desktop::portable_from_current_exe().unwrap_or_else(|e| {
                log::warn!("[paths] current_exe недоступен ({}), корень = '.'", e);
                DesktopPathLayout::portable(PathBuf::from("."))
            });
            Arc::new(l)
        }
    })
}

/// Папка установки (десктоп: рядом с exe) — для детектора DevRepo/Installed.
pub fn exe_dir() -> PathBuf {
    layout().exe_dir()
}

/// Данные приложения (sessions/, king_orch.log, конфиг).
pub fn data_dir() -> PathBuf {
    layout().data_dir()
}

/// Каталог материализованных bundled-ресурсов (Android: `<data>/bundled/<version>`).
/// Desktop-раскладка возвращает None — ресурсы уже лежат рядом с exe.
pub fn bundled_data_dir() -> Option<PathBuf> {
    layout().bundled_data_dir()
}

/// Кэш/временные (spill, scratch).
pub fn cache_dir() -> PathBuf {
    layout().cache_dir()
}

/// Корень движков (`llamacpp/`, `trellis/`, `skintokens/` — подпапки).
pub fn engines_dir() -> PathBuf {
    layout().engines_dir()
}

/// Артефакты сессии: `<база>/<kind>_outputs/<session>`.
pub fn artifacts_dir(kind: ArtifactKind, session: &str) -> PathBuf {
    layout().artifacts_dir(kind, session)
}

/// База артефактов вида (для гейтов источников excel/diag).
pub fn artifacts_root(kind: ArtifactKind) -> PathBuf {
    layout().artifacts_root(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ленивый фолбэк: `layout()` доступен без `init()` и даёт режим Portable
    /// (контракт прежнего поведения — всё рядом с exe).
    ///
    /// Desktop-only: на Android ленивого фолбэка нет (паника с причиной), потому
    /// что `current_exe()` = `/system/bin` и OnceLock зафиксировал бы его навсегда.
    #[cfg(not(mobile))]
    #[test]
    fn lazy_fallback_is_portable() {
        let l = layout();
        assert_eq!(l.mode(), platform_contract::LayoutMode::Portable);
        assert!(!l.exe_dir().as_os_str().is_empty());
    }
}
