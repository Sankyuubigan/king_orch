//! Очередь тяжёлых вычислений за VRAM: LLM и image-движок живут по очереди.
//!
//! Правило `desktop_rust_tauri/rules.md §6.5`: тяжёлые модели грузятся
//! поочередно, после отработки объект уничтожается (`Drop`) ради VRAM
//! следующего шага. Здесь — та же идея для двух процессов: перед
//! `generate_image`/`edit_image` llama-server приостанавливается
//! (`suspend_for_external_compute`, владение через scope, не taskkill),
//! после — перезапускается (`resume_after_external_compute`, KV-кэш теряется).
//!
//! Ресурсная ошибка (нет памяти) — не «плохие аргументы»: ретраи с просьбой
//! «вызови снова» бессмысленны, отвечаем честно сразу (core §2.2, §1.7.1).

use super::consts::AGENT_ERROR_PREFIX;
use crate::infra::tools::ToolError;

/// Маркеры ресурсной ошибки image/video-preflight (SSOT формулировок — плагин,
/// `plugin-media-gen-engine/src/engine/preflight.rs::resource_markers`;
/// здесь только детект текста для маршрутизации ретраев). Каноны video-preflight
/// («Недостаточно VRAM/места на диске», 27.10.26) живут в этом списке наравне
/// с image-канонами: маркер, которого нет в списке, снова маскируется в
/// «внутренняя ошибка media-движка» и порождает слепые ретраи модели.
pub fn is_resource_error(output: &str) -> bool {
    let lower = output.to_lowercase();
    output.contains("Недостаточно памяти")
        || output.contains("Недостаточно RAM")
        || output.contains("Недостаточно VRAM")
        || output.contains("Недостаточно места на диске")
        || output.contains("не стал готов за 300 сек")
        // Баг C (21.11.2026): CUDA OOM в середине job (sd-server вернул
        // `failed` с «CUDA out of memory») — та же ресурсная категория,
        // что и preflight-отказ: повтор НЕ прибавит памяти (спец: повтор
        // бесполезен), честный финал вместо 3 слепых ретраев модели.
        || lower.contains("out of memory")
}

/// Детерминированная сетап-ошибка media-тула: бандл не скачан/недокачан,
/// движок не установлен, бандла нет в каталоге. Media-тулы выдают её как
/// `ToolError::NotFound`, чей Display начинается с «Не найдено: » —
/// повтор «вызови СНОВА» не может изменить состояние диска, ретрай запрещён.
pub fn is_setup_error(output: &str) -> bool {
    output.contains("Не найдено: ")
}

/// Честный финал при сетап-ошибке: текст уже содержит причину и инструкцию
/// («Активный бандл … скачан не полностью: нет файлов … Скачайте его в
/// Настройки → …»), добавляем только маркер агентской ошибки.
pub fn setup_error_fatal(output: &str) -> String {
    format!("{} {}", AGENT_ERROR_PREFIX, output)
}

/// Ошибка с конкретной причиной в Display (детерминированный отказ или
/// неверные аргументы): агенту отдаём честный текст, маскировать = ложь
/// (core §2.2). Обезличенный текст остаётся только для Io/Timeout —
/// их причины и так пишет лог. Исключение (БАГ-3, 06.11.26): краш движка
/// рефайна — Io, но плагин вкладывает в текст хвост stderr движка после
/// маркера ENGINE_LOG_REASON («Причина по логу движка:») — причина в самом
/// тексте, маскировать = ложь (12-минутная генерация не должна умирать
/// глухим «внутренняя ошибка media-движка»).
pub fn is_honest_tool_error(e: &ToolError) -> bool {
    match e {
        ToolError::NotFound(_) | ToolError::Usage(_) | ToolError::Forbidden(_) => true,
        ToolError::Io(msg) => {
            // SSOT маркера — ядро media-gen-core (C4): фасад плагина desktop-only.
            msg.contains(media_gen_core::engine::ENGINE_LOG_REASON)
        }
        _ => false,
    }
}

/// Честный финал при ресурсной ошибке: без ретраев, с цифрами из preflight.
pub fn resource_error_fatal(agent_id: &str, tool_name: &str, output: &str) -> String {
    format!(
        "{} Нет памяти для '{}' (агент '{}'): {}. Текстовая модель была выгружена, но памяти всё равно не хватило — уменьши контекст или закрой другие GPU-программы.",
        AGENT_ERROR_PREFIX, tool_name, agent_id, output
    )
}

/// Хинт модели после ресурсной ошибки: запрещает повтор тем же способом.
#[allow(dead_code)]
pub fn resource_error_retry_hint(tool_name: &str, output: &str) -> String {
    format!(
        "[РЕЗУЛЬТАТ ИНСТРУМЕНТА {}]:\n{}\n\n⚠️ Ресурсная ошибка: повтор тем же способом бесполезен (памяти не прибавится). НЕ повторяй вызов.",
        tool_name, output
    )
}

pub fn tool_error_to_output(tool_name: &str, e: ToolError) -> String {
    format!("Ошибка '{}': {}", tool_name, e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_resource_errors() {
        assert!(is_resource_error("Ошибка 'generate_image': Ошибка ввода/вывода: Недостаточно памяти: минимум ~8.6 ГБ VRAM"));
        assert!(is_resource_error("Недостаточно RAM: нужно ~13 ГБ"));
        assert!(!is_resource_error("Ошибка 'generate_image': Неверные аргументы: prompt_en пуст"));
        assert!(!is_resource_error("Готово за 12.3 сек"));
    }

    /// Баг C (21.11.2026): CUDA OOM в середине job (боевая форма из лога юзера
    /// 00:21 — sd-server вернул job `failed` с «CUDA out of memory») — ресурсная
    /// категория: ретраи слепы, честный финал сразу.
    #[test]
    fn detects_cuda_oom_from_job_failed() {
        assert!(is_resource_error(
            "Ошибка 'generate_image': Генерация не удалась: CUDA error: out of memory (buffer size 6239022080 bytes)"
        ));
        assert!(is_resource_error(
            "Ошибка 'generate_image': Генерация не удалась: cudaMalloc failed: out of memory"
        ));
        // Обычные ошибки генерации OOM-маркером не задеваются.
        assert!(!is_resource_error(
            "Ошибка 'generate_image': Неверные аргументы: prompt_en пуст"
        ));
    }

    /// Боевой текст из лога 27.10.26 (video-preflight q4km, 29.5 ГБ свободно):
    /// раньше формула «Не хватает RAM» не матчилась → маскировка в
    /// «внутренняя ошибка media-движка» → 3 слепых ретрая модели. Канон
    /// «Недостаточно RAM» обязан распознаваться через полный путь ошибок
    /// (ToolError::Io → Display «Ошибка ввода/вывода: …»).
    #[test]
    fn detects_video_preflight_ram_from_real_log() {
        let output = "Ошибка 'generate_video': Ошибка ввода/вывода: Недостаточно RAM: \
             нужно ≥ 30.0 ГБ свободной, фактически 29.5 ГБ. Закройте другие приложения \
             или возьмите бандл легче.";
        assert!(is_resource_error(output), "видео-RAM-канон обязан матчиться: {}", output);
    }

    /// Каноны video-preflight 27.10.26 (SSOT — preflight.rs::resource_markers
    /// плагина): VRAM и диск тоже маршрутятся честно, без маскировки.
    #[test]
    fn detects_video_preflight_vram_and_disk() {
        assert!(is_resource_error(
            "Ошибка 'generate_video': Ошибка ввода/вывода: Недостаточно VRAM: нужно ≥ 12.0 ГБ на карте, фактически 8.0 ГБ."
        ));
        assert!(is_resource_error(
            "Ошибка 'generate_video': Ошибка ввода/вывода: Недостаточно места на диске: для докачки нужно ≥ 31.7 ГБ на томе D:\\, свободно 10.0 ГБ."
        ));
    }

    #[test]
    fn resource_fatal_is_honest() {
        let msg = resource_error_fatal("image_generator", "generate_image", "Недостаточно памяти: минимум ~8.6 ГБ");
        assert!(msg.contains(AGENT_ERROR_PREFIX));
        assert!(msg.contains("8.6"));
        assert!(!msg.contains("попробуй снова"));
    }

    #[test]
    fn detects_setup_errors() {
        // Точный текст media.rs resolve_bundle_for_tools (ToolError::NotFound → Display).
        let bundle = "Ошибка 'generate_image': Не найдено: Активный бандл «qwen-image-2.1-turbo-viggle-q4km» скачан не полностью: нет файлов Qwen-Image-2.1-viggle-turbo-v0.3-6step-Q4_K_M.gguf. Скачайте его в Настройки → «Наборы моделей» (движок изображений).";
        assert!(is_setup_error(bundle));
        assert!(is_setup_error("Не найдено: Движок изображений не установлен. Откройте Настройки → «Движок изображений»."));
        // Ресурсные/аргументные/системные тексты — НЕ сетап-ошибки.
        assert!(!is_setup_error("Ошибка 'generate_image': Неверные аргументы: prompt_en пуст"));
        assert!(!is_setup_error("Ошибка ввода/вывода: Недостаточно памяти"));
        // «не найден» (тул не найден) ≠ «Не найдено: » (NotFound-причина).
        assert!(!is_setup_error("Ошибка: Инструмент 'generate_image' не найден."));
    }

    #[test]
    fn setup_fatal_keeps_honest_text() {
        let honest = "Ошибка 'generate_image': Не найдено: Активный бандл «x» скачан не полностью: нет файлов a.gguf. Скачайте его в Настройки → «Наборы моделей».";
        let msg = setup_error_fatal(honest);
        assert!(msg.starts_with(AGENT_ERROR_PREFIX));
        assert!(msg.contains("скачан не полностью"));
        assert!(msg.contains("Скачайте его"));
        // Финал — не ретрай-приказ: модель не должна получить «вызови СНОВА».
        assert!(!msg.contains("СНОВА"));
    }

    #[test]
    fn honest_tool_error_classes() {
        use crate::infra::tools::ToolError;
        assert!(is_honest_tool_error(&ToolError::NotFound("скачан не полностью".to_string())));
        assert!(is_honest_tool_error(&ToolError::Usage("prompt_en пуст".to_string())));
        assert!(is_honest_tool_error(&ToolError::Forbidden("запрещено".to_string())));
        assert!(!is_honest_tool_error(&ToolError::Io("spawn упал".to_string())));
        assert!(!is_honest_tool_error(&ToolError::Timeout("таймаут".to_string())));
    }

    /// БАГ-3 (06.11.26): краш движка рефайна с хвостом stderr обязан проходить
    /// как честный — иначе 12-минутная генерация умирает глухим «внутренняя
    /// ошибка media-движка» (боевой лог: «cannot update model sources during
    /// execution --- model_manager_files.cpp:80» агенту не дошёл).
    #[test]
    fn engine_crash_with_log_tail_is_honest() {
        use crate::infra::tools::ToolError;
        let crash = ToolError::Io(format!(
            "sd-cli (рефайн) завершился с ошибкой (код Some(1)). {}: \
             [E] cannot update model sources during execution --- model_manager_files.cpp:80 | \
             [E] generate failed --- main.cpp:926",
            plugin_media_gen_engine::engine::ENGINE_LOG_REASON
        ));
        assert!(is_honest_tool_error(&crash), "краш с хвостом = честный");
        assert!(!is_honest_tool_error(&ToolError::Io(
            "Ошибка ожидания sd-cli: канал закрыт".to_string()
        )));
    }
}
