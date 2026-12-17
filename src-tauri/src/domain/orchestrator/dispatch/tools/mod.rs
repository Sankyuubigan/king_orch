//! Ядро исполнения инструментов (`run_tool_core`) и группы инструментов по
//! capability. Каждая группа — свой подмодуль с методом
//! `RunContext::try_handle_<группа>`, который возвращает `None`, если тул не
//! его группы, и `Some((output, found, succeeded))`, если его.
//!
//! Порядок проверок в `run_tool_core` идентичен исходной if-цепочке
//! `dispatch.rs` (декомпозиция 17.12.2026 — ЧИСТЫЙ перенос, поведение не
//! менялось).

use super::super::*;
use serde_json::Value;

mod code;
mod diag;
mod envelope;
mod excel;
mod ffmpeg;
mod media;
mod mesh;
mod net;
mod refmod;
mod rig;
mod spill;
mod todo;

/// Медиа-инструменты движка изображений/видео, исполняемые локальным
/// диспетчером (без MCP). SSOT трёх ранее расходившихся условий: `upscale_image`
/// в них упускался и проваливался в «Инструмент 'upscale_image' не найден»
/// (см. tasks/21.10.26 …md §1.1, лог 00:57). Набор обязан совпадать с тем, что
/// исполняет пара `infra::execute_image_tool` / `infra::execute_video_tool`
/// (media.rs: "generate_image" | "edit_image" | "upscale_image";
/// video.rs: "generate_video"). Без "generate_video" здесь тул падал в
/// MCP-поиск (сервера «media» не существует) и отвечал «Инструмент не найден».
pub(super) fn is_media_tool(tool: &str) -> bool {
    matches!(tool, "generate_image" | "edit_image" | "upscale_image" | "generate_video")
}

/// 3D-инструменты движка trellis.cpp (§1 AGENTS.md): исполняются парой
/// `infra::execute_mesh_tool` / реестра артефактов сессии. Набор обязан
/// совпадать с исполняемым (mesh.rs: "generate_mesh") — симметрично
/// is_media_tool.
pub(super) fn is_mesh_tool(tool: &str) -> bool {
    matches!(tool, "generate_mesh")
}

/// Риг-тулы (этап 2, PRP «Риггинг skin-tokens.md») — тот же класс честных
/// стопов, что у mesh (сетап-ошибка движка риггинга не лечится ретраем).
pub(super) fn is_rig_tool(tool: &str) -> bool {
    matches!(tool, "rig_mesh")
}

/// Нормализация пути для сравнения с allow-read списком (Windows: сепаратор
/// и регистр не значимы; паттерн ffmpeg.rs::normalized_path).
pub(super) fn normalized_mesh_path(path: &str) -> String {
    path.replace('/', "\\").to_ascii_lowercase()
}

/// Узкая санитизация сохраняемого тела мысли (ТЗ спеца, Задача 4): удаляет
/// ТОЛЬКО сами литералы тегов `</?think[^>]*>` и одиночные канальные маркеры
/// (`<|channel>`, `<channel|>`, `</|channel>`, `<|turn>`), БЕЗ `.*$` —
/// текст после случайно вложенного `<think>` СОХРАНЯЕТСЯ. Категорически НЕ
/// `clean_thought_tags` (там `(?s)<think[^>]*>.*$` сносит всё до конца).
/// Отдельно срезает ОБРУБОК незакрытого тега в самом конце тела (ТЗ спеца
/// 17.12.2026, сессия 1797388289525: `Elemenт 4: <th` — движок оборвал
/// генерацию посреди тега): `(?is)</?t(?:h(?:i(?:n(?:k)?)?)?)?\s*$` ловит
/// только `<`/`</` + префикс `t|th|thi|thin|think` в конце строки, обычный
/// `<` внутри текста не трогает. Схлопывает `\n{3,}` → `\n\n`, делает trim.
pub(super) fn sanitize_thought_body(s: &str) -> String {
    let mut out = s.to_string();
    if let Ok(re) = regex::Regex::new(r"(?is)</?think[^>]*>") {
        out = re.replace_all(&out, "").to_string();
    }
    for marker in ["<|channel>", "<channel|>", "</|channel>", "<|turn>"] {
        out = out.replace(marker, "");
    }
    if let Ok(re) = regex::Regex::new(r"(?is)</?t(?:h(?:i(?:n(?:k)?)?)?)?\s*$") {
        out = re.replace_all(&out, "").to_string();
    }
    if let Ok(re) = regex::Regex::new(r"\n{3,}") {
        out = re.replace_all(&out, "\n\n").to_string();
    }
    out.trim().to_string()
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Чистое исполнение ОДНОГО инструмента (код-тулы/MCP/todo/read_spill) БЕЗ
    /// изменений истории сообщений и счётчиков. Единое ядро для legacy-конверта
    /// (execute_tool_call) и нативного OpenAI tools[] (execute_native_tool_calls).
    /// Применяет плагин-слой on_tool_result и пишет диагностический лог результата.
    /// Возвращает (output, found).
    pub(super) fn run_tool_core(&mut self, tool_name: &str, arguments: &Value) -> (String, bool, bool) {
        // Цепочка групп — тот же порядок, что исходные ветки if/else-if:
        // read_spill → todo → code → media → mesh (concept_prompt → generate_mesh)
        // → rig → excel → ffmpeg → net (web → browser → fetch → assist → research
        // → youtube) → refmod → diag. Не найдено ни одной группой — прежний
        // терминальный текст «Инструмент не найден».
        let (mut output, tool_found, tool_succeeded) =
            if let Some(r) = self.try_handle_spill(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_todo(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_code(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_media(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_mesh(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_rig(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_excel(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_ffmpeg(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_net(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_refmod(tool_name, arguments) { r }
            else if let Some(r) = self.try_handle_diag(tool_name, arguments) { r }
            else { (envelope::not_found(tool_name), false, false) };
        // 4.5: плагин-слой — точка расширения результата инструмента (pass-through по умолчанию).
        crate::infra::plugins::global_plugins().on_tool_result(
            &self.agent.id,
            tool_name,
            &mut output,
        );
        (self.log_cb)(format!(
            "🔧 Инструмент '{}' (агент '{}') вернул результат ({} символов): {}",
            tool_name,
            self.agent.name,
            output.chars().count(),
            safe_truncate(&output, 300)
        ));
        (output, tool_found, tool_succeeded)
    }
}

#[cfg(test)]
mod sanitize_tests {
    use super::*;

    /// Санитизация тела мысли (ТЗ спеца, Задача 4): литералы тегов удаляются,
    /// текст ПОСЛЕ вложенного `<think>` сохраняется (кириллическая «т» в
    /// «Elemenт» из сессии 1797240596280 не маскирует фидбэк).
    #[test]
    fn sanitize_thought_body_strips_tags_but_keeps_following_text() {
        let cleaned = sanitize_thought_body("мысль 1\nElemenт 4: <think>\nмысль 2");
        assert!(!cleaned.contains("<think>"), "тег обязан удалиться: {cleaned}");
        assert!(cleaned.contains("мысль 2"), "текст после тега обязан сохраниться: {cleaned}");
        assert!(cleaned.contains("Elemenт 4:"), "контекст вокруг тега обязан сохраниться: {cleaned}");
        // Канальные маркеры и схлопывание пустых строк.
        let cleaned2 = sanitize_thought_body("<|channel>мысль\n\n\n\nконец<|turn>");
        assert!(!cleaned2.contains("<|channel>") && !cleaned2.contains("<|turn>"), "{cleaned2}");
        assert!(cleaned2.contains("конец"), "{cleaned2}");
        assert!(!cleaned2.contains("\n\n\n"), "тройные переносы обязаны схлопнуться: {cleaned2:?}");
    }

    /// ТЗ спеца 17.12.2026 (сессия 1797388289525): движок оборвал генерацию
    /// посреди тега, в истории остался хвост `Elemenт 4: <th`. Обрубок в самом
    /// конце тела обязан исчезнуть, текст мысли — сохраниться.
    #[test]
    fn sanitize_thought_body_strips_trailing_partial_tag() {
        assert_eq!(
            sanitize_thought_body("мысль 1\nElemenт 4: <th"),
            "мысль 1\nElemenт 4:"
        );
        // Обрубок любой глубины + незакрытый закрывающий тег.
        assert_eq!(sanitize_thought_body("мысль <think"), "мысль");
        assert_eq!(sanitize_thought_body("мысль </thi"), "мысль");
        // Обычный `<` в тексте и НЕ в самом конце не трогается.
        assert_eq!(sanitize_thought_body("a < b, c < d"), "a < b, c < d");
        assert_eq!(sanitize_thought_body("хвост текста <"), "хвост текста <");
        assert_eq!(sanitize_thought_body("<tn это не тег"), "<tn это не тег");
    }
}
