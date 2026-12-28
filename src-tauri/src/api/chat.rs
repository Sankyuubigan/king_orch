use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

use crate::api::AppState;
use crate::domain;
use crate::infra::{
    self, llm_history, sanitize_filename_token, ChatAttachment, ChatMessage, CloudEndpoint,
    LlmMessage, ModelParams, SubCall,
};

// ─── Лог-файл ───
// Единый log::Log из plugin-log-collector (core rules §2.5): king_orch.log РЯДОМ
// С EXE (даже если приложение падает на старте), dev-зеркало test/last_logs.txt
// и событие «logs:message» для вкладки «Логи». Записи уровня ERROR/паника
// дополнительно уходят в облако, если юзер не отключил настройку.

/// Отмены пользователем (Stop) — не сбои: они не попадают в телеметрию.
fn is_user_cancel(msg: &str) -> bool {
    msg.contains("Отменено") || msg.contains("Прервано")
}

#[derive(Serialize)]
pub struct ChatResponse {
    text: String,
    sub_calls: Vec<SubCall>,
    messages: Vec<ChatMessage>,
    /// "gpu" / "cpu" — как реально работала модель в этом запросе
    engine_mode: String,
    /// Скорость последней генерации (tok/s)
    engine_tok_per_sec: f64,
    /// Причина CPU-режима (пусто, если GPU)
    engine_mode_detail: String,
    /// Текст ошибки, если прогон завершился сбоем (см. has_error в ChatRunResult).
    /// None — успешный прогон. Позволяет фронту отличать «ошибку» от «нормального
    /// ответа», даже когда подробности уже показаны системным сообщением в чате.
    has_error: Option<String>,
    /// Суммарное число запросов к облачной LLM за этот чат (сессию).
    cloud_requests: u64,
}

fn parse_thought_from_log(msg: &str) -> Option<(String, String, f32)> {
    let rest = msg.strip_prefix("💭 Мысль ")?;

    // Extract depth marker: "Name [d=N] (action) [⏱time]: thought"
    let d_start = rest.find(" [d=")?;
    let agent_name = rest[..d_start].to_string();
    let after_d = &rest[d_start + 4..];
    let d_end = after_d.find(']')?;
    let depth: usize = after_d[..d_end].parse().ok()?;

    // Only primary agents (depth=0) emit agent_thought events
    if depth != 0 {
        return None;
    }

    let time_sec = rest
        .rfind("[⏱")
        .and_then(|start| {
            let after = &rest[start + 4..];
            let end = after.find("с]")?;
            after[..end].parse::<f32>().ok()
        })
        .unwrap_or(0.0);
    let colon_pos = rest.rfind("]: ").or_else(|| rest.rfind("): "));
    let thought = colon_pos
        .map(|p| rest[p + 3..].to_string())
        .unwrap_or_default();
    if thought.is_empty() {
        None
    } else {
        Some((agent_name, thought, time_sec))
    }
}

#[derive(Serialize, Clone)]
pub struct ToolCallEvent {
    author: String,
    tool: String,
    /// Есть только в событии старта вызова (аргументы JSON)
    args: Option<String>,
    /// Есть только в событии результата (ужатый вывод инструмента)
    result: Option<String>,
}

/// Парсинг логов вида:
///   "🔧 Агент 'X' вызвал инструмент Y: args"           — старт вызова
///   "🔧 Инструмент 'Y' (агент 'X') вернул результат ..." — результат
fn parse_tool_from_log(msg: &str) -> Option<ToolCallEvent> {
    let rest = msg.strip_prefix("🔧 ")?;

    // Старт вызова: "Агент 'X' вызвал инструмент Y: args"
    if let Some(pos) = rest.find(" вызвал инструмент ") {
        let before = &rest[..pos];
        let agent_name = before
            .strip_prefix("Агент ")
            .and_then(|s| s.strip_prefix('\''))
            .and_then(|s| s.split_once('\'').map(|(n, _)| n.to_string()))
            .unwrap_or_else(|| before.trim_matches('\'').to_string());
        let after = &rest[pos + " вызвал инструмент ".len()..];
        let (tool, args) = match after.split_once(": ") {
            Some((t, a)) => (t.to_string(), Some(a.to_string())),
            None => (after.to_string(), None),
        };
        return Some(ToolCallEvent {
            author: agent_name,
            tool,
            args,
            result: None,
        });
    }

    // Результат: "Инструмент 'Y' (агент 'X') вернул результат (N символов): out"
    if let Some(pos) = rest.find(" вернул результат (") {
        let before = &rest[..pos]; // "Инструмент 'Y' (агент 'X')"
        let q1 = before.find('\'')?;
        let q2 = before[q1 + 1..].find('\'')? + q1 + 1;
        let tool = before[q1 + 1..q2].to_string();
        let agent_start = before.find("(агент '")?;
        let agent_name = before[agent_start + "(агент '".len()..]
            .trim_end_matches(')')
            .trim_end_matches('\'')
            .to_string();
        let tail = &rest[pos + " вернул результат (".len()..];
        let (_, output) = tail.split_once(" символов): ")?;
        return Some(ToolCallEvent {
            author: agent_name,
            tool,
            args: None,
            result: Some(output.to_string()),
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::{parse_thought_from_log, parse_tool_from_log};

    #[test]
    fn parses_tool_call_start() {
        let evt = parse_tool_from_log("🔧 Агент 'search-specialist' вызвал инструмент WebSearch: {\"query\":\"курс доллара\"}")
            .expect("должно распарсить старт вызова");
        assert_eq!(evt.author, "search-specialist");
        assert_eq!(evt.tool, "WebSearch");
        assert_eq!(evt.args.as_deref(), Some("{\"query\":\"курс доллара\"}"));
        assert!(evt.result.is_none());
    }

    #[test]
    fn parses_tool_call_result_with_cyrillic_agent() {
        let evt = parse_tool_from_log("🔧 Инструмент 'WebSearch' (агент 'search-specialist') вернул результат (5 символов): тест")
            .expect("должно распарсить результат вызова");
        assert_eq!(evt.author, "search-specialist");
        assert_eq!(evt.tool, "WebSearch");
        assert_eq!(evt.result.as_deref(), Some("тест"));
        assert!(evt.args.is_none());
    }

    #[test]
    fn parses_tool_call_result_with_cyrillic_agent_and_rus_tool() {
        let evt = parse_tool_from_log("🔧 Инструмент 'batch_get_agent_report' (агент 'soma_translator') вернул результат (11 символов): отчёт готов")
            .expect("должно распарсить результат с кириллическим агентом");
        assert_eq!(evt.author, "soma_translator");
        assert_eq!(evt.tool, "batch_get_agent_report");
        assert_eq!(evt.result.as_deref(), Some("отчёт готов"));
    }

    #[test]
    fn parses_tool_call_result_no_agent_part() {
        assert!(parse_tool_from_log("🔧 Что-то другое").is_none());
    }

    #[test]
    fn parses_thought_log() {
        let (agent, thought, time) = parse_thought_from_log(
            "💭 Мысль search-specialist [d=0] (инструмент WebSearch) [⏱2.6с]: Найду курс доллара",
        )
        .expect("должно распарсить мысль");
        assert_eq!(agent, "search-specialist");
        assert_eq!(thought, "Найду курс доллара");
        assert!((time - 2.6).abs() < 0.01);
    }

    #[test]
    fn parses_thought_log_ignores_subagents() {
        assert!(parse_thought_from_log(
            "💭 Мысль worker [d=1] (инструмент WebSearch) [⏱1.0с]: что-то"
        )
        .is_none());
    }
}

/// Хартбит живости хода: пока команда реально исполняется (очередь движка,
/// спавн LLM, ожидание облака, тулы), каждые TURN_HEARTBEAT_SECS шлёт фронту
/// событие `progress` — для фронт-сторожа (chat.ts, 15 мин тишины) это и есть
/// heartbeat («работает»). Без него долгий облачный вызов без status/progress
/// (инцидент 28.12.2026, сессия 1798464479985: аналитик gateway:top-lead-tier
/// ~17.5 мин) гасил индикатор и врал «обработка остановлена», хотя ход дошёл
/// до конца. Drop гасит задачу на любом выходе из команды — утечка невозможна.
struct TurnHeartbeat(tokio::task::JoinHandle<()>);

impl Drop for TurnHeartbeat {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Период хартбита: сторож фронтенда проверяется каждые 30 с при лимите
/// 15 мин, десятисекундный тик даёт три подтверждения живости на каждую
/// проверку.
const TURN_HEARTBEAT_SECS: u64 = 10;

#[tauri::command]
pub async fn chat_request(
    app: AppHandle,
    state: State<'_, AppState>,
    model_path: String,
    agent_id: String,
    message: String,
    history: Vec<ChatMessage>,
    context_size: u32,
    prompt_tokens: u32,
    max_gen_tokens: u32,
    reasoning_budget: Option<u32>,
    kv_quant_keys: bool,
    kv_quant_values: bool,
    model_params: ModelParams,
    attachments: Vec<ChatAttachment>,
    mmproj_path: Option<String>,
    session_id: String,
    // Режим исполнения графа, выбранный в чате: `detailed` | `fused`.
    //
    // `None` = «не переопределять»: решение остаётся за полем `strategy:` в файле
    // графа (дефолт — Detailed). Переопределение нужно, чтобы попробовать Fused на
    // одном разговоре, не правя YAML, и чтобы UI мог показать, что режим
    // изменён относительно файла.
    execution_strategy: Option<String>,
) -> Result<ChatResponse, String> {
    // ── Регистрация хода: один активный ход на сессию ──
    // Повторный запрос той же сессии отвергается честной ошибкой (его итог всё
    // равно перезаписал бы историю первого хода). Гард снимает ход с реестра
    // на любом выходе из команды. Ходы разных сессий идут параллельно.
    let registration = state.register_turn(&session_id)?;
    // Архив логов сессии (PRP 261119): строки log:: этого хода ДОПОЛНИТЕЛЬНО
    // дописываются в <exe>/session_logs/<session_id>.log и переживают
    // перезапуск приложения (карта сохраняемости — AGENTS.md §4).
    infra::set_current_session(Some(&session_id));
    let cancel_flag = registration.handle.cancel.clone();
    let mut stop_rx = registration.stop_rx;
    let _turn_guard = crate::api::TurnGuard::new(&state, registration.key.clone());
    let session_key = registration.key;

    // Конфиг здесь ТОЛЬКО читается: путь запроса не пишет глобальный файл
    // (параллельные ходы двух вкладок не должны соревноваться за app_config.json).
    // Значения слайдеров (context_size/max_gen/reasoning_budget) персистятся
    // в момент изменения в UI (set_config_value), а не на каждом запросе.
    let cfg = infra::load_config(&app);
    let _ = reasoning_budget; // берётся из конфига ниже (поле UI не передаёт)
    let reasoning_budget = cfg.reasoning_budget;
    // Variant A: KV-квант всегда выключен (ответственность с юзера снята).
    // BeeLlama получает KVarN через source.runtime в engine_sources.json.
    // Входящие kv_quant_* из API игнорируются — молча force false.
    let _ = (kv_quant_keys, kv_quant_values);
    let kv_quant_keys = false;
    let kv_quant_values = false;

    let is_cloud = model_path.starts_with("gateway:");
    // Роутеры, выключенные 28.11.2026 (ExtremeRouter/OmniRoute), и 9Router,
    // выпиленный из плагина 21.12.2026: сохранённая модель с таким префиксом —
    // честная ошибка, а не молчаливый маршрутиз куда-то ещё (§0.7).
    if infra::config::is_disabled_router_model(&model_path) {
        let msg = format!(
            "Роутер модели «{model_path}» больше не поддерживается — остался только Gateway. Выберите другую модель."
        );
        log::warn!("{msg}");
        return Err(msg);
    }

    // ── Хартбит живости хода ──
    // Честный индикатор опирается на события самого бэкенда: пока команда
    // исполняется, фронт раз в 10 секунд получает подтверждение «работаю».
    // Сторож срабатывает только на мёртвый ход (нет ни событий, ни хартбита).
    // `progress` — существующее событие-heartbeat (FE onProgress проценты
    // игнорирует), payload как у status_cb.
    let heartbeat_app = app.clone();
    let heartbeat_session = session_id.clone();
    let heartbeat = TurnHeartbeat(tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(
            TURN_HEARTBEAT_SECS,
        ));
        loop {
            tick.tick().await;
            let _ = heartbeat_app.emit(
                "progress",
                serde_json::json!({ "sessionId": heartbeat_session, "progress": 0 }),
            );
        }
    }));
    let _heartbeat_guard = heartbeat;
    let engine_dir = infra::get_engine_dir(&app);

    // ── Гейт локального движка: один llama-server в VRAM за раз ──
    // Облачные ходы идут мимо гейта (VRAM не трогают) и выполняются параллельно
    // с чем угодно. Локальный ход берёт слот ДО spawn'а движка; «Стоп» пока ход
    // в очереди мгновенно выводит его (select на канал отмены), не грузя модель.
    let engine_permit = if is_cloud {
        None
    } else {
        let gate = state.local_engine_gate.clone();
        // Owned-пермит ('static): он переезжает в spawn_blocking и живёт
        // ровно до конца run_chat.
        match gate.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => {
                let _ = app.emit(
                    "status",
                    serde_json::json!({
                        "sessionId": session_id,
                        "text": "⏳ Локальный движок занят другим чатом — ход в очереди…",
                    }),
                );
                log::info!("[queue] ход {}: ждёт освобождения локального движка", session_key);
                let acquire = gate.acquire_owned();
                tokio::pin!(acquire);
                loop {
                    tokio::select! {
                        permit = &mut acquire => {
                            log::info!("[queue] ход {}: слот движка получен", session_key);
                            break Some(permit.expect("гейт движка не закрывается"));
                        }
                        _ = &mut stop_rx => {
                            log::info!("[queue] ход {}: отменён пользователем из очереди", session_key);
                            return Err("Отменено пользователем (ход убран из очереди на движок)".to_string());
                        }
                    }
                }
            }
        }
    };

    // ── Endpoint облачного роутера (C4, PRP 261128_0153) ──
    // На мобильных плагина cloud-routers нет — честный отказ до всякого
    // маршрута (§0.7: ошибку доставляет существующий путь Result, новых
    // механизмов нет).
    #[cfg(not(mobile))]
    async fn build_cloud_endpoint(
        app: &AppHandle,
        model_path: &str,
    ) -> Result<CloudEndpoint, String> {
        // Разбор префикса — SSOT плагина (`from_model_path`): выпиленные
        // роутеры (9router и др.) не резолвятся — честный отказ без фоллбэка.
        let Some((router_id, _)) = plugin_cloud_routers::RouterId::from_model_path(model_path)
        else {
            return Err(format!("Некорректный префикс облачной модели: {model_path}"));
        };
        plugin_cloud_routers::commands::ensure_started(app.clone(), router_id.to_string())
            .await
            .map_err(|error| format!("Облачный роутер недоступен: {}", error))?;
        let config = plugin_cloud_routers::router::config::load_config(app, router_id);
        Ok(CloudEndpoint {
            base_url: config.base_url(router_id),
            api_key: config.api_key,
            // SSOT имён — `RouterId::label()` плагина: имя фактического роутера
            // резолвится ОДИН РАЗ здесь и разносится в статус/логи/бейдж.
            router_label: router_id.label().to_string(),
        })
    }
    #[cfg(mobile)]
    async fn build_cloud_endpoint(
        app: &AppHandle,
        model_path: &str,
    ) -> Result<CloudEndpoint, String> {
        // Разбор префикса — SSOT плагина: на телефоне единственный облачный
        // роутер — встроенный Gateway; 9Router выпилен 21.12.2026. Называем
        // причину, а не «неизвестный роутер».
        let Some((router_id, _)) = plugin_cloud_routers::RouterId::from_model_path(model_path)
        else {
            return Err(format!(
                "Модель «{model_path}» недоступна на Android: облачные модели — только через gateway:<модель>."
            ));
        };
        // Старт шлюза синхронный (поток-владелец с multi-thread runtime),
        // поэтому spawn_blocking: не блокируем async-рантайм хоста.
        let app_work = app.clone();
        let (base_url, api_key) = tauri::async_runtime::spawn_blocking(move || {
            plugin_cloud_routers::mobile::gateway_endpoint(&app_work)
        })
        .await
        .map_err(|e| format!("Задача запуска шлюза прервана: {}", e))??;
        log::info!("☁️ Android: чат через встроенный gateway {}", base_url);
        Ok(CloudEndpoint {
            base_url,
            api_key,
            router_label: router_id.label().to_string(),
        })
    }

    // Текст отказа за отсутствие локального движка: на мобильных совет
    // «Установить движок» ведёт в несуществующий раздел — честный текст
    // платформенно-специфичен.
    #[cfg(not(mobile))]
    fn local_engine_missing_message() -> String {
        "Движок llama.cpp не установлен (нет llama-server.exe).\n\
         Откройте Настройки → «Движок запуска нейромоделей» и нажмите «Установить движок»."
            .to_string()
    }
    #[cfg(mobile)]
    fn local_engine_missing_message() -> String {
        "Локальный движок llama.cpp недоступен на Android в этой сборке".to_string()
    }

    let cloud_endpoint = if is_cloud {
        Some(build_cloud_endpoint(&app, &model_path).await?)
    } else {
        if !infra::llamacpp_installer::has_any_installed(&engine_dir) {
            let msg = local_engine_missing_message();
            log::warn!("{}", msg);
            return Err(msg.to_string());
        }
        let _ = &engine_dir;
        None
    };

    let format_type = cfg.prompt_format.clone();

    // ── Автодокачка mmproj ──
    // Если фронтенд не успел докачать проектор (модель добавлена вручную), а в
    // запросе есть вложения — докачиваем по каталогу до запуска движка.
    let mmproj_path = match mmproj_path {
        Some(p) => Some(p),
        None if !is_cloud && !attachments.is_empty() => {
            match infra::ensure_mmproj_for_model(&model_path).await {
                Ok(Some(p)) => Some(p),
                Ok(None) => {
                    log::warn!(
                        "mmproj для модели не найден в каталоге — мультимодальный режим недоступен"
                    );
                    None
                }
                Err(e) => {
                    log::warn!("Не удалось докачать mmproj: {}", e);
                    None
                }
            }
        }
        None => None,
    };

    // ── Резолвер mmproj для оркестратора (PRP 04.11.26, Шаг 3) ──
    // Домен решает КОГДА нужен проектор (vision-агент в графе + картинки в
    // контексте, включая исторические — там AppHandle недоступен), api
    // поставляет возможность (каталог + докачка). block_on безопасен:
    // run_chat живёт в spawn_blocking (поток блокирующего пула, не внутри
    // async-poll).
    let mmproj_resolver: Option<Box<dyn Fn(&str) -> Option<String> + Send + Sync>> = if is_cloud {
        None
    } else {
        Some(Box::new(move |model_path: &str| {
            match tauri::async_runtime::block_on(infra::ensure_mmproj_for_model(model_path)) {
                Ok(Some(projector)) => Some(projector),
                _ => None,
            }
        }))
    };

    let agents_dir = infra::find_agents_dir(&app);

    // ── sessionId в каждом payload ──
    // События ходов разных чатов летят одним broadcast-каналом: единственный
    // способ фронту развести их по вкладкам — sessionId в payload каждого.
    let app_log = app.clone();
    let log_session = session_id.clone();
    let log_cb = move |msg: String| {
        log::info!("[LLM] {}", msg);
        // Повтор генерации после сбоя (orchestrator/mod.rs): фронт обязан
        // сбросить стрим-буферы — дельты новой попытки не должны приклеиться
        // к недописанному тексту оборванной (статус при этом показывает юзеру, что идёт повтор).
        if msg.starts_with("🔄 Движок LLM ответил не с первого раза")
            || msg.starts_with("⏳ Движок не отдал результат вовремя")
        {
            let _ = app_log.emit("stream_reset", serde_json::json!({ "sessionId": log_session }));
            let _ = app_log.emit(
                "status",
                serde_json::json!({ "sessionId": log_session, "text": "Сбой ответа — повторяю запрос…" }),
            );
        }
        // Шаг 7 (план 01.11.26, D2): новая итерация агента — сброс стрим-пузыря
        // (дельты следующего вызова не приклеиваются к тексту предыдущего).
        if msg.starts_with("🧹 Сброс стрима: новая итерация") {
            let _ = app_log.emit("stream_reset", serde_json::json!({ "sessionId": log_session }));
        }
        if let Some((agent_name, thought, time_sec)) = parse_thought_from_log(&msg) {
            let _ = app_log.emit(
                "agent_thought",
                serde_json::json!({ "sessionId": log_session, "author": agent_name, "thought": thought, "time_sec": time_sec }),
            );
        }
        if let Some(evt) = parse_tool_from_log(&msg) {
            let _ = app_log.emit(
                "agent_tool_call",
                serde_json::json!({
                    "sessionId": log_session,
                    "author": evt.author,
                    "tool": evt.tool,
                    "args": evt.args,
                    "result": evt.result,
                }),
            );
        }
    };

    let app_status = app.clone();
    let status_session = session_id.clone();
    let status_cb = move |msg: String, progress: u8| {
        let _ = app_status.emit(
            "status",
            serde_json::json!({ "sessionId": status_session, "text": msg }),
        );
        let _ = app_status.emit(
            "progress",
            serde_json::json!({ "sessionId": status_session, "progress": progress }),
        );
    };

    let app_subcall = app.clone();
    let subcall_session = session_id.clone();
    let subcall_cb = move |subcall: &SubCall| {
        let _ = app_subcall.emit(
            "subcall_done",
            serde_json::json!({ "sessionId": subcall_session, "subcall": subcall }),
        );
    };

    let app_stream = app.clone();
    let stream_session = session_id.clone();
    let stream_meta = Arc::new(Mutex::new(domain::StreamMeta::default()));
    let meta_for_cb = stream_meta.clone();
    let stream_cb = move |chunk: String| {
        let (kind, author, expect_tool_call) = {
            let mut m = meta_for_cb.lock().expect("stream_meta lock poisoned");
            // Динамическое переключение: пока LLM генерирует  блок,
            // стримим как "thought". Когда  закрылся — переключаем
            // на "message" чтобы появилась болванка ответа.
            if m.kind == "message" && !m.thinking_done {
                m.buffer.push_str(&chunk);
                if m.buffer.contains("</think>") || m.buffer.contains("</think ") {
                    //  закрылся — переключаем на message
                    m.thinking_done = true;
                    m.buffer.clear();
                } else if m.buffer.contains("<think>") || m.buffer.contains("<think ") {
                    // Всё ещё внутри think блока — стримим как thought
                    let _ = app_stream.emit(
                        "stream_chunk",
                        serde_json::json!({ "sessionId": stream_session, "kind": "thought", "author": m.author, "text": chunk, "expect_tool_call": m.expect_tool_call }),
                    );
                    return;
                } else if !m.buffer.is_empty() {
                    // Нет  в буфере — значит LLM пишет обычный текст
                    // сразу (без think). Переключаем на message.
                    m.thinking_done = true;
                }
            }
            (m.kind.clone(), m.author.clone(), m.expect_tool_call)
        };
        if kind.is_empty() {
            return;
        }
        let _ = app_stream.emit(
            "stream_chunk",
            serde_json::json!({ "sessionId": stream_session, "kind": kind, "author": author, "text": chunk, "expect_tool_call": expect_tool_call }),
        );
    };

    // Мысли модели (`reasoning_content` в SSE) идут отдельным каналом от
    // движка: они НЕ часть ответа, и под envelope-json их нельзя смешивать с
    // текстом. Фронтенд уже умеет рисовать их в блоке «Мысли агентов»
    // (stream_chunk с kind=thought), поэтому шлём туда же, только отдельным
    // payload. Без этого юзер на reasoning-моделях смотрит в пустой экран,
    // пока движок думает (инцидент 24.09.2026: 1493 токена мыслей за 20 минут).
    let app_reason = app.clone();
    let reason_session = session_id.clone();
    let reason_meta = stream_meta.clone();
    let reasoning_cb = move |chunk: String| {
        let author = {
            let m = reason_meta.lock().expect("stream_meta lock poisoned");
            m.author.clone()
        };
        let _ = app_reason.emit(
            "stream_chunk",
            serde_json::json!({ "sessionId": reason_session, "kind": "thought", "author": author, "text": chunk }),
        );
    };

    let bins_dir =
        crate::infra::bin_downloader::get_bins_dir(&crate::infra::storage::app_data_root());
    let log_cb_for_result = log_cb.clone();
    // Prompt-log: снимок точного входа модели (правило «модель видит только записанное»).
    // Путь best-effort по timestamp; если директория недоступна — лог просто не пишется.
    // session_id в имени — параллельные ходы разных чатов не затирают логи друг друга.
    let prompt_log_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let prompt_log = Some(crate::infra::storage::app_data_root().join("prompt_logs").join(format!(
        "{}_{}_{}.prompt_log.jsonl",
        sanitize_filename_token(&agent_id),
        sanitize_filename_token(&session_id),
        prompt_log_ts
    )));

    if is_cloud {
        log_cb(format!(
            "📐 Промпт: ~{} токенов, max_gen={}, ожидаемый финал: ~{}/{} (контекст конфига; фактический слот логирует оркестратор)",
            prompt_tokens,
            max_gen_tokens,
            prompt_tokens + max_gen_tokens,
            context_size
        ));
        let router_label = cloud_endpoint
            .as_ref()
            .map(|endpoint| endpoint.router_label.as_str())
            .unwrap_or("облачный роутер");
        log_cb(format!(
            "☁️ {router_label}: VRAM приложения не используется"
        ));
    } else {
        let file_mb = std::fs::metadata(&model_path)
            .map(|m| m.len() as f64 / (1024.0 * 1024.0))
            .unwrap_or(0.0);
        let effective_ctx = (prompt_tokens + max_gen_tokens + 128).min(context_size);
        let total_mb =
            infra::estimate_vram_mb(&model_path, effective_ctx, kv_quant_keys, kv_quant_values);
        let kv_mb = (total_mb - file_mb).max(0.0);
        log_cb(format!(
            "📐 Промпт: ~{} токенов, max_gen={}, ожидаемый финал: ~{}/{} (контекст конфига; фактический слот логирует оркестратор)",
            prompt_tokens,
            max_gen_tokens,
            prompt_tokens + max_gen_tokens,
            context_size
        ));
        log_cb(format!(
            "💾 Ожидаемое потребление VRAM (GPU): Модель ~{:.1} МБ + Кэш ~{:.1} МБ = Итого ~{:.1} МБ",
            file_mb, kv_mb, total_mb
        ));
    }

    let cloud_requests = state.cloud_counter(&session_id);
    let session_id_for_block = session_id.clone();
    let run_result = tokio::task::spawn_blocking(move || {
        // Слот гейта живёт ровно до конца хода: VRAM занята, пока идёт
        // run_chat, и освобождается только с его завершением (Drop пермита).
        let _engine_permit = engine_permit;
        // ── Контроль утечек: RSS приложения до и после запроса ──
        // Рост между последовательными запросами = утечка в приложении.
        let app_rss_before = crate::infra::current_process_rss();

        let run_result = domain::run_chat(
            log_cb.clone(),
            status_cb,
            subcall_cb,
            stream_cb,
            reasoning_cb,
            agents_dir,
            bins_dir,
            engine_dir,
            model_path,
            agent_id,
            message,
            history,
            attachments,
            context_size,
            max_gen_tokens,
            kv_quant_keys,
            kv_quant_values,
            reasoning_budget,
            model_params,
            format_type,
            mmproj_path,
            mmproj_resolver,
            cancel_flag,
            stream_meta,
            prompt_log,
            session_id_for_block,
            cloud_endpoint,
            cloud_requests.clone(),
            cfg.workdir.clone(),
            execution_strategy,
        );
        let app_rss_after = crate::infra::current_process_rss();
        match (app_rss_before, app_rss_after) {
            (Some(b), Some(a)) => log_cb(format!(
                "📊 RSS приложения: до={} МБ, после={} МБ (дельта {} МБ)",
                b / 1048576,
                a / 1048576,
                (a as i64 - b as i64) / 1048576
            )),
            _ => log_cb("⚠️ Не удалось измерить RSS приложения (sysinfo)".to_string()),
        }
        run_result
    })
    .await;

    // Ошибки запроса ОБЯЗАНЫ попасть в лог и телеметрию (не только в UI).
    // Отмены пользователем — не сбои, их не трекаем.
    let result = match run_result {
        Err(join_err) => {
            let m = format!("chat_request (spawn_blocking): {}", join_err);
            log::error!("{}", m);
            return Err(m);
        }
        Ok(Err(e)) => {
            if !is_user_cancel(&e) {
                log::error!("chat_request (run_chat): {}", e);
            }
            return Err(e);
        }
        Ok(Ok(r)) => r,
    };
    if result.messages.is_empty() {
        log::warn!(
            "chat_request: run_chat вернул Ok, но messages[] пуст (фронтенд получит пустой ответ)"
        );
    }

    log_cb_for_result(format!(
        "DEBUG chat_request: result.messages.len={}, types_authors={:?}",
        result.messages.len(),
        result
            .messages
            .iter()
            .map(|m| (m.msg_type.clone(), m.author.clone()))
            .collect::<Vec<_>>()
    ));

    // Событие для UI-индикатора «GPU/CPU» в шапке чата
    let _ = app.emit(
        "engine_mode",
        serde_json::json!({
            "sessionId": session_id,
            "mode": result.engine_mode,
            "tok_per_sec": result.engine_tok_per_sec,
            "detail": result.engine_mode_detail,
        }),
    );

    let total_cloud = state.cloud_total(&session_id);

    Ok(ChatResponse {
        text: result.text,
        sub_calls: result.sub_calls,
        messages: result.messages,
        engine_mode: result.engine_mode,
        engine_tok_per_sec: result.engine_tok_per_sec,
        engine_mode_detail: result.engine_mode_detail,
        has_error: result.has_error,
        cloud_requests: total_cloud,
    })
}

/// Остановить обработку в КОНКРЕТНОМ чате (`session_id`): поднимает флаг
/// отмены хода (его опрашивает цикл агента) и стреляет мгновенным каналом
/// (выводит ход из очереди на локальный движок). Ходы ДРУГИХ чатов не
/// затрагиваются — параллельные сессии независимы.
#[tauri::command]
pub fn stop_processing(state: State<'_, AppState>, session_id: String) -> Result<(), String> {
    if state.cancel_turn(&session_id) {
        log::info!("[stop] ход сессии {} отменён пользователем", session_id);
    } else {
        log::warn!(
            "[stop] активного хода сессии {} нет — отменять нечего",
            session_id
        );
    }
    Ok(())
}

/// Режим графа: системный промпт самого «тяжёлого» агента графа — см.
/// domain::orchestrator::build_worst_agent_prompt (переехал в домен, SSOT).

/// Для Live-превью токенов: возвращает сырую строку промпта, как она будет выглядеть для LLM
#[tauri::command]
pub fn get_prompt_preview(
    app: AppHandle,
    model_path: String,
    agent_id: String,
    message: String,
    history: Vec<ChatMessage>,
    attachments: Vec<ChatAttachment>,
) -> Result<String, String> {
    let agents_dir = crate::infra::find_agents_dir(&app);
    // Каталог через TTL-кэш (domain::catalog_cache, 01.11.26): команда зовётся
    // на каждую паузу набора текста (debounce 400 мс), а раньше перечитывала
    // весь каталог (115 .md + 22 .yaml) с диска на КАЖДЫЙ вызов.
    let catalog = crate::domain::catalog_snapshot(&agents_dir)?;
    let agents = &catalog.agents;

    // Системный промпт: либо конкретного .md-агента, либо — в режиме графа —
    // самого «тяжёлого» агента графа (worst-case для оценки VRAM).
    let (mut system_prompt, uses_image_selection, receives_bundle_marker) =
        match crate::domain::agent_manager::resolve_agent(agents, None, &agent_id) {
            Ok(agent) => {
                let mut tools = crate::domain::builtin_tools();
                tools.extend(crate::infra::image_tool_schemas(&agent.tools));
                tools.extend(crate::infra::video_tool_schemas(&agent.tools));
                tools.extend(crate::infra::mesh_tool_schemas(&agent.tools));
                tools.extend(crate::infra::rig_tool_schemas(&agent.tools));
                tools.extend(crate::infra::excel_tool_schemas(&agent.tools));
                tools.extend(crate::infra::ffmpeg_tool_schemas(&agent.tools));
                tools.extend(crate::infra::refmod_tool_schemas(&agent.tools));
                tools.extend(crate::infra::diag_tool_schemas(&agent.tools));
                tools.extend(crate::infra::web_tool_schemas(&agent.tools));
                tools.extend(crate::infra::research_tool_schemas(&agent.tools));
                tools.extend(crate::infra::assist_tool_schemas(&agent.tools));
                tools.extend(crate::infra::fetch_tool_schemas(&agent.tools));
                tools.extend(crate::infra::browser_tool_schemas(&agent.tools));
                tools.extend(crate::infra::youtube_tool_schemas(&agent.tools));
                // MCP выведен из эксплуатации (04.12.2026): `mcp_servers:` больше не
                // источник инструментов — считать его в has_tools значило бы обещать
                // модели тулы, которых нет (промпт с блоком инструментов, пустой по факту).
                let has_tools = !agent.tools.is_empty();
                let prompt = crate::domain::build_system_prompt(
                    agent, &history, has_tools, &tools, 2048, None, false, false, false,
                );
                let uses_image_selection = crate::domain::agent_consumes_image_catalog(agent);
                let receives_bundle_marker =
                    crate::domain::agent_receives_bundle_marker(agent);
                (prompt, uses_image_selection, receives_bundle_marker)
            }
            Err(_) => {
                // Не .md-агент — возможно, это ID графа (канонический путь без .yaml).
                let wf = crate::domain::workflow_engine::parser::resolve_workflow(&catalog.workflows, &agent_id)
                    .ok_or("Entry point не найден: нет ни .md агента, ни workflow с таким ID")?;
                let (prompt, _) = crate::domain::build_worst_agent_prompt(agents, wf, &history);
                let uses_image_selection = wf.nodes.iter().any(|node| {
                    node.agent
                        .as_deref()
                        .and_then(|aid| {
                            crate::domain::workflow_engine::parser::resolve_agent_in_workflow(
                                agents, wf, aid,
                            )
                            .ok()
                        })
                        .is_some_and(crate::domain::agent_consumes_image_catalog)
                });
                let receives_bundle_marker = wf.nodes.iter().any(|node| {
                    node.agent
                        .as_deref()
                        .and_then(|aid| {
                            crate::domain::workflow_engine::parser::resolve_agent_in_workflow(
                                agents, wf, aid,
                            )
                            .ok()
                        })
                        .is_some_and(crate::domain::agent_receives_bundle_marker)
                });
                (prompt, uses_image_selection, receives_bundle_marker)
            }
        };
    let request_media = crate::domain::RequestMedia::build(&attachments, &history);
    // F5 (29.10.26): превью обязано показывать ровно тот промпт, который
    // получит модель. FLUX (01.11.26): маркер получают и generate-only агенты.
    // Рефактор веток (01.11.26): сборка через ЕДИНЫЙ
    // `full_media_prompt_block` (каталог → маркер → [ВЕТКА БАЗЫ]) — тот же
    // сборщик, что у оркестратора, расхождение превью и промпта структурно
    // невозможно.
    let media_facts = if uses_image_selection || receives_bundle_marker {
        crate::domain::active_image_bundle_facts()
    } else {
        None
    };
    let catalog_part = if uses_image_selection {
        request_media.candidate_prompt()
    } else {
        String::new()
    };
    let media_block = crate::domain::full_media_prompt_block(&catalog_part, media_facts.as_ref());
    if !media_block.is_empty() {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&media_block);
    }

    let mut llm_messages: Vec<LlmMessage> = vec![LlmMessage {
        role: "system".to_string(),
        content: system_prompt,
        ..Default::default()
    }];

    for msg in llm_history(&history) {
        let mut message = msg.to_llm_message();
        if uses_image_selection {
            message
                .content
                .push_str(&request_media.message_suffix(msg.id.as_deref()));
        }
        llm_messages.push(message);
    }

    if !message.is_empty() {
        llm_messages.push(LlmMessage {
            role: "user".to_string(),
            content: message,
            ..Default::default()
        });
    }

    let pf = crate::infra::PromptFormat::detect_from_path(&model_path);
    Ok(pf.format_messages(&llm_messages))
}
