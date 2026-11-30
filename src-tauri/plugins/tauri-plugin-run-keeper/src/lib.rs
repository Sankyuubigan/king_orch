//! 🏃 tauri-plugin-run-keeper — King Orch (C7, PRP 261128_0153)
//!
//! Foreground service (`foregroundServiceType="dataSync"`) на время прогона
//! чата: сворачивание приложения не даёт системе убить ход. Постоянного
//! сервиса НЕТ — старт на `start`, стоп на `stop` (в конце хода или при
//! ошибке). Android 14/15 лимит dataSync (6 ч/24 ч) обрабатывается
//! `Service.onTimeout()` — сервис останавливается штатно (см. Kotlin).
//!
//! Десктоп: команды — честный no-op (сервис-механика там не существует).
//!
//! Фронтенд: `invoke("plugin:run-keeper|start")` / `|stop` из
//! `ChatController.setProcessingState` — единственной SSOT-точки хода.

use tauri::{plugin::Builder as PluginBuilder, Manager, Runtime};

mod commands;
mod desktop;
#[cfg(mobile)]
mod mobile;

#[cfg(desktop)]
use desktop::RunKeeper;
#[cfg(mobile)]
use mobile::RunKeeper;

mod error;
pub use error::{Error, Result};

/// Инициализация: `.plugin(tauri_plugin_run_keeper::init())`.
pub fn init<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    PluginBuilder::new("run-keeper")
        .invoke_handler(tauri::generate_handler![commands::start, commands::stop])
        .setup(|app, api| {
            #[cfg(mobile)]
            let handle = mobile::init(app, api)?;
            #[cfg(desktop)]
            let handle = desktop::init(app, api)?;
            app.manage(handle);
            Ok(())
        })
        .build()
}
