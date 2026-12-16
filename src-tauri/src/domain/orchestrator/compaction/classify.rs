//! Детекторы класса ошибки обмена с движком: переполнение контекста,
//! недоступность сервера, таймаут.
//!
//! Перенесено из `compaction.rs` (декомпозиция 17.12.2026), поведение не менялось.

/// Детект переполнения контекста по тексту ошибки генерации (llama-server / HTTP).
///
/// ВАЖНО: матчинг должен быть ТОЧНЫМ, а не «похожее слово». Диагностика
/// `STREAM_DIAGNOSTIC` всегда содержит безобидную строку `n_ctx_slot = 12800`
/// (размер слота), поэтому голый `contains("n_ctx")` ловил ЛЮБУЮ ошибку —
/// включая падение/обрыв сервера. Раньше это давало ложное «переполнение» →
/// `truncate_largest` резал текст на 22 символа → повтор в мёртвый сервер →
/// бесконечный цикл с вечным прогрессбаром (инцидент media-flow, 24.09.2026).
///
/// Признаки переполнения (сервер жив и сказал «не влезает»):
/// - `"prompt is too long"` / `"context length exceeded"`
/// - `"the request exceeds the available context size"`
/// - `"n_ctx: N" в паре с exceed/too long`
/// - `"kv cache" + full/размер`
/// - HTTP 400 с текстом про context/length
pub(crate) fn is_context_overflow(err: &str) -> bool {
    let e = err.to_lowercase();
    if e.contains("prompt is too long")
        || e.contains("context length")
        || e.contains("exceeds the available context")
        || e.contains("exceed context")
        || e.contains("too many tokens")
        || e.contains("sliding window")
        || (e.contains("kv cache") && (e.contains("full") || e.contains("size")))
    {
        return true;
    }
    // `n_ctx` — только рядом со словом переполнения; голое `n_ctx_slot = 12800`
    // из диагностики НЕ является переполнением.
    e.contains("n_ctx")
        && (e.contains("exceed")
            || e.contains("too long")
            || e.contains("exceed context")
            || e.contains("full"))
}

/// Детект «сервер недоступен» (процесс упал / соединение отвергнуто / оборвался
/// стрим). Это НЕ переполнение контекста: повторять такой запрос после обрезки
/// текста бессмысленно — надо либо перезапустить движок, либо честно упасть.
pub(crate) fn is_server_unavailable(err: &str) -> bool {
    let e = err.to_lowercase();
    e.contains("os error 10061")
        || e.contains("os error 10054")
        || e.contains("os error 10052")
        || e.contains("connection refused")
        || e.contains("connection reset")
        || e.contains("health_failed")
        || e.contains("server_exited")
        || e.contains("server_missing")
        || (e.contains("tcp connect error") && e.contains("10061"))
        // Облако вернуло «пустой успех» (HTTP 200 без данных): транзиентный
        // глюк роутера возможен, поэтому сюда попадает один ретрай
        // существующего механизма; если пустота повторилась — юзер получит
        // внятную ошибку с маркером плагина. Маркер импортируется через
        // инфраструктурную дверь (SSOT плагина), литерала здесь нет.
        || crate::infra::is_cloud_empty_stream_error(err)
        // Обрыв ответа на середине (terminated-стримы роутера, инцидент
        // 25.10.2026) и повторяемые транспортные сбои (HTTP 5xx / «стрим не
        // дочитан») — «Google рвётся, это норма»: ретрай по решению владельца.
        // 4xx остаётся вне класса — это дефект запроса/конфигурации.
        || crate::infra::is_cloud_truncated_error(err)
        || crate::infra::is_cloud_retryable_transport_error(err)
}

/// Детект таймаута обмена с движком — НЕ переполнение контекста.
///
/// Инцидент 24.09.2026 (GTX 1070 Ti, 8 ГБ): таймаут стрима попадал в
/// `is_context_overflow`, `truncate_largest` резал сообщение на 22 символа и
/// запрос уходил заново — четыре бесполезных попытки по 30 секунд. Усечение
/// тут не помогает: текст не виноват, виновата скорость машины.
///
/// Возвращать `true` надо только когда повтор имеет смысл (движок мог
/// освободиться), поэтому «мёртвый сервер» сюда НЕ входит — он уже отдан
/// `is_server_unavailable`.
///
/// Облачное «молчание больше порога тишины» ([cloud_timeout]) — ровно этот
/// класс: шлюз мог ожить, повтор имеет смысл. А штатная отмена юзером
/// ([cloud_cancelled]) — терминальное решение человека: ретрай ЗАПРЕЩЁН.
pub(crate) fn is_stream_timeout(err: &str) -> bool {
    // Отмена юзером — НЕ таймаут: повторять действует против воли человека,
    // поэтому её отсекаем ПЕРВОЙ строкой.
    if crate::infra::is_cloud_cancelled_error(err) {
        return false;
    }
    let e = err.to_lowercase();
    if is_server_unavailable(err) {
        return false;
    }
    e.contains("[stream-retry-before-first-token]")
        || e.contains("stream_diagnostic")
        || e.contains("prompt eval не завершился")
        || e.contains("генерация остановилась: нет данных от движка")
        || e.contains("не ответил http-статусом")
        || crate::infra::is_cloud_timeout_error(err)
}
