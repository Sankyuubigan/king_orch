#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Тонкий бутстраппер (Фаза 0.3 Android-порта): вся логика запуска живёт в
// king_orch_lib (lib.rs), чтобы `tauri::mobile_entry_point` имел легальную
// точку входа для Android/iOS. Здесь ничего не добавлять.
fn main() {
    king_orch_lib::run();
}
