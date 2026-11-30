use tauri::{AppHandle, Manager, Runtime};

use crate::{RunKeeper, Result};

/// Старт foreground-сервиса (dataSync) на время прогона. Десктоп — no-op.
///
/// R биндится аргументом AppHandle<R> (паттерн tauri-plugin-updater):
/// голый State<'_, RunKeeper<R>> без другого R-биндинга макро не выводит
/// (E0283, доказано check11/check12).
#[tauri::command]
pub(crate) fn start<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    let run_keeper = app.state::<RunKeeper<R>>();
    run_keeper.start()
}

/// Стоп сервиса: конец хода, ошибка или явный пользовательский «Стоп».
/// Десктоп — no-op.
#[tauri::command]
pub(crate) fn stop<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    let run_keeper = app.state::<RunKeeper<R>>();
    run_keeper.stop()
}
