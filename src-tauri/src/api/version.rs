//! M2 (PRP Android-gateway): версия приложения без desktop-only апдейтера.
//!
//! Плагин `plugin-about-updates` (владелец команды `plugin:about-updates|get_app_version`)
//! на Android не регистрируется — панель «О приложении» показывала «Версия: ?».
//! Хостовая команда читает тот же `package_info().version` (SSOT — tauri.conf.json),
//! не добавляя второй источник правды.

/// Версия хост-приложения ( распаковывается из package_info, без плагина).
#[tauri::command]
pub fn get_app_version(app: tauri::AppHandle) -> String {
    app.package_info().version.to_string()
}
