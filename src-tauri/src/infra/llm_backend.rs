use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

// Облачные роутеры — кросс-платформенные с G3 (PRP Android-gateway):
// на Android шлюз работает in-process внутри приложения (G2), поэтому клиент
// и детекторы ошибок доступны обеим платформам. Desktop-ONLY остаётся
// установка/спавн внешнего бинаря — внутри плагина.
use plugin_cloud_routers::router::client::{self, ChatMessage, ChatRequest};
use plugin_cloud_routers::router::client_error::{
    is_retryable_transport_error, CloudStreamError, CLOUD_CANCELLED_MARKER,
    CLOUD_EMPTY_STREAM_MARKER, CLOUD_TIMEOUT_MARKER, CLOUD_TRUNCATED_MARKER,
};
use llama_engine_core::engine::llm_types::{GenerationResult, LlmMetrics};
use llama_engine_core::engine::{
    ChatAttachment, GrammarSpec, LlmMessage, LlamaEngine, ModelParams, ToolCall, ToolDefinition,
};
// E2: `StreamExt::next` для SSE-чтения тела ответа ПК-хоста. Трейт нужен
// только remote-ветке, но импорт на уровне модуля — чтобы не тащить `use`
// внутрь async-блока (там он был невидим для внешней области).
use futures_util::StreamExt;

#[derive(Clone, Debug)]
pub struct CloudEndpoint {
    pub base_url: String,
    pub api_key: Option<String>,
    /// Фактическое имя облачного роутера для показа человеку (SSOT —
    /// `RouterId::label()` плагина cloud-routers: «9Router», «Gateway»).
    /// Вместо хардкода «9Router» — который лгал при подключении через другой
    /// роутер (жалоба владельца 10.11.26).
    pub router_label: String,
}

/// E2 (PRP 261128_0153): адрес ПК-хоста с OpenAI-совместимым API.
///
/// Отдельный тип, а не переиспользование `CloudEndpoint`: у ПК-хоста нет
/// роутер-лейбла и другой владелец ключа (bearer к ЧУЖОМУ серверу в локальной
/// сети). Смешение типов сделало бы выбор движка неявным — ветка `cloud`
/// строила бы облачный клиент для remote-модели.
#[derive(Clone, Debug)]
pub struct RemoteHostEndpoint {
    pub base_url: String,
    pub api_key: Option<String>,
}

/// Распознавание класса «облако вернуло пустой успех» (HTTP 200 без данных).
///
/// Дверной хелпер (§7 архитектуры): домен обязан работать с инфраструктурой
/// через `crate::infra`, а не импортировать плагин напрямую. Маркер берётся
/// единственной константой из плагина — строковых литералов здесь быть
/// не должно (SSOT). G3: облачный шлюз работает и на Android (in-process).
pub fn is_cloud_empty_stream_error(err: &str) -> bool {
    err.contains(CLOUD_EMPTY_STREAM_MARKER)
}

/// Класс «провайдер оборвал ответ на середине» ([cloud_truncated]): контент
/// пришёл частично, но признак конца стрима ([DONE]/finish_reason) — нет.
/// Тихо обрезанный текст как полный ответ запрещён; оркестратор трактует
/// как повторяемый транспортный отказ (инцидент 25.10.2026, terminated-стримы).
pub fn is_cloud_truncated_error(err: &str) -> bool {
    err.contains(CLOUD_TRUNCATED_MARKER)
}

/// Повторяемый транспортный сбой облака (HTTP 5xx / обрыв тела ответа):
/// именно эти классы ретраятся («Google рвётся — это норма»); 4xx — дефект
/// конфигурации, ретрай бессмыслен. Детектор — SSOT плагина.
pub fn is_cloud_retryable_transport_error(err: &str) -> bool {
    is_retryable_transport_error(err)
}

/// Класс «облако молчало дольше порога тишины» ([cloud_timeout]): живая
/// очередь провайдера под него не попадает — любой байт сбрасывает порог.
/// Распознаётся оркестратором как повторяемый транспортный отказ (тихий
/// ретрай допустим), но НЕ как «мёртвый сервер» (та била по бесполезным
/// ретраям) и НЕ как переполнение контекста.
pub fn is_cloud_timeout_error(err: &str) -> bool {
    err.contains(CLOUD_TIMEOUT_MARKER)
}

/// Штатный исход «юзер нажал Стоп» ([cloud_cancelled]): НЕ ошибка
/// провайдера и НЕ таймаут — ретраи запрещены, это терминальное решение
/// пользователя. Display ошибки начинается с «Прервано пользователем» —
/// детектор оркестратора (mod.rs) опирается на эту фразу.
pub fn is_cloud_cancelled_error(err: &str) -> bool {
    err.contains(CLOUD_CANCELLED_MARKER)
}

/// Максимум повторов запроса при `finish_reason=length` от провайдера
/// (инцидент 24.10.2026, pattern_finder: gemini отдала 217 видимых символов
/// и обрезалась). Инвариант облачной границы: downstream получает либо
/// полный ответ, либо Err — тихо обрезанного текста не существует.
const CLOUD_LENGTH_RETRIES_MAX: u32 = 1;


fn attachment_data_url(attachment: &ChatAttachment) -> Result<String, String> {
    if !attachment.data_base64.is_empty() {
        return Ok(format!(
            "data:{};base64,{}",
            attachment.mime_type, attachment.data_base64
        ));
    }
    if attachment.is_dir.unwrap_or(false) {
        return Err(format!("Папку нельзя передать модели как файл: {}", attachment.file_name));
    }
    let path = attachment
        .file_path
        .as_deref()
        .ok_or_else(|| format!("У вложения '{}' нет ни пути, ни данных", attachment.file_name))?;
    let bytes = fs::read(path).map_err(|error| {
        log::error!("Не удалось прочитать вложение {:?}: {}", path, error);
        format!("Не удалось прочитать вложение '{}': {}", attachment.file_name, error)
    })?;
    if bytes.is_empty() {
        return Err(format!("Вложение '{}' пустое", attachment.file_name));
    }
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{};base64,{}", attachment.mime_type, encoded))
}

fn materialize_attachments(
    attachments: Option<&[ChatAttachment]>,
) -> Result<Option<Vec<ChatAttachment>>, String> {
    let Some(items) = attachments else {
        return Ok(None);
    };
    let mut materialized = Vec::with_capacity(items.len());
    for item in items {
        let mut copy = item.clone();
        if copy.data_base64.is_empty() {
            let data_url = attachment_data_url(item)?;
            let encoded = data_url
                .split_once(",")
                .map(|(_, value)| value)
                .ok_or_else(|| "Не удалось получить base64 вложения".to_string())?;
            copy.data_base64 = encoded.to_string();
        }
        materialized.push(copy);
    }
    Ok(Some(materialized))
}

/// Облачный бэкенд (C3/G3). Доступен на обеих платформах: на desktop через
/// внешний шлюз-процесс, на Android — через встроенный in-process gateway (G2).
struct CloudEngine {
    endpoint: CloudEndpoint,
    model: String,
    stream_cb: Arc<dyn Fn(String) + Send + Sync>,
    pending_tools: Mutex<Option<Vec<ToolDefinition>>>,
    requests: Arc<AtomicU64>,
}

impl CloudEngine {
    fn generate<F, L>(
        &self,
        messages: &[LlmMessage],
        _max_tokens: usize,
        params: &ModelParams,
        tool_choice: Option<&str>,
        tools: Option<Vec<ToolDefinition>>,
        attachments: Option<&[ChatAttachment]>,
        cancel_flag: Option<Arc<AtomicBool>>,
        mut progress_cb: F,
        log_cb: L,
    ) -> Result<GenerationResult, String>
    where
        F: FnMut(f32, &str),
        L: Fn(String),
    {
        // Обновление шлюза «на ходу» (P2): пока подменяется бинарь, шлюз
        // закрывает приём новых запросов (`503 gateway_updating` + Retry-After),
        // а начатые ответы дорабатывает. Хост не должен ловить этот отказ в
        // турн пользователя: ждём конца обновления здесь. Своя очередь не
        // нужна — run_chat уже живёт в spawn_blocking, и ожидание не занято
        // async-воркером. Если потолок ожидания истёк, запрос идёт как есть:
        // шлюз ответит 503, и это будет честная ошибка, а не вечное молчание.
        if plugin_cloud_routers::update_gate::is_updating() {
            log_cb(format!(
                "☁️ {}: шлюз обновляется — ждём завершения обновления...",
                self.endpoint.router_label
            ));
            // Ожидание опрашивает cancel_flag каждые 250 мс: если юзер нажал
            // «Стоп», чат обязан отмениться, даже когда обновление зависло.
            match plugin_cloud_routers::update_gate::wait_until_ready_cancellable(
                plugin_cloud_routers::update_gate::MAX_WAIT,
                cancel_flag.as_deref(),
            ) {
                plugin_cloud_routers::update_gate::WaitOutcome::Ready => {}
                plugin_cloud_routers::update_gate::WaitOutcome::TimedOut => {
                    log_cb(
                        "☁️ [cloud-guard] обновление шлюза не завершилось за потолок ожидания — запрос уходит как есть"
                            .into(),
                    );
                }
                plugin_cloud_routers::update_gate::WaitOutcome::Cancelled => {
                    return Err(format!(
                        "Прервано пользователем (облачный запрос отменён до отправки: шлюз обновляется) {CLOUD_CANCELLED_MARKER}"
                    ));
                }
            }
        }
        let tools = match tools {
            Some(tools) => Some(
                tools
                    .into_iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| {
                        format!(
                            "Не удалось сериализовать tools {}: {}",
                            self.endpoint.router_label, e
                        )
                    })?,
            ),
            None => None,
        };
        // Инвариант формы запроса (инцидент 20.10.2026): `tool_choice` без
        // непустого `tools[]` — невалидный запрос по контракту OpenAI.
        // Локальный движок поле молча игнорирует, а облако форвардит
        // буквально — и провайдер отдаёт мгновенный пустой стрим
        // (роутер-лог: validator ×3 «IN 8763 · OUT 0» ≈0.6с). Семантику
        // домена принуждения переводим в валидную форму на этой границе:
        // нет тулов на wire — нет и принуждения.
        let tool_choice = match tools.as_deref() {
            Some(items) if !items.is_empty() => tool_choice,
            _ => {
                if tool_choice.is_some() {
                    log::warn!(
                        "☁️ tool_choice проигнорирован: на wire нет tools[] — вместо невалидного запроса уходит обычный выбор модели"
                    );
                    log_cb(
                        "☁️ [cloud-guard] tool_choice сброшен: инструментов в запросе нет".into(),
                    );
                }
                None
            }
        };
        let mut messages: Vec<ChatMessage> = messages
            .iter()
            .map(|message| ChatMessage {
                role: message.role.clone(),
                content: serde_json::Value::String(message.content.clone()),
                tool_calls: message.tool_calls.clone(),
                tool_call_id: message.tool_call_id.clone(),
            })
            .collect();
        if let Some(items) = attachments.filter(|items| !items.is_empty()) {
            let mut parts = Vec::with_capacity(items.len() + 1);
            let last_user = messages.iter().rposition(|message| message.role == "user");
            if let Some(index) = last_user {
                if let Some(text) = messages[index].content.as_str() {
                    parts.push(serde_json::json!({"type": "text", "text": text}));
                }
            }
            for attachment in items {
                parts.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": {"url": attachment_data_url(attachment)?}
                }));
            }
            if let Some(index) = last_user {
                messages[index].content = serde_json::Value::Array(parts);
            } else {
                messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: serde_json::Value::Array(parts),
                    tool_calls: None,
                    tool_call_id: None,
                });
            }
        }
        let request = ChatRequest {
            model: self.model.clone(),
            messages,
            // Инвариант wire-формы (инцидент 24.10.2026, pattern_finder): поле
            // `max_tokens` на облачную границу не проходит. Бюджет генерации —
            // концепт локального движка (резерв KV-кэша в VRAM); у облачных
            // thinking-моделей max_tokens накрывает мысли + ответ вместе
            // (gemini: OUT 2044 из бюджета 2048, видимыми — 217 символов,
            // finish_reason=length), поэтому лимит не отправляется вовсе.
            max_tokens: None,
            temperature: Some(params.temperature),
            tools,
            tool_choice: tool_choice.map(str::to_string),
            stream: true,
        };
        log_cb(format!(
            "☁️ {}: один вызов модели «{}»",
            self.endpoint.router_label, self.model
        ));
        let stream_cb = self.stream_cb.clone();
        // Гейт обрыва по длине (инцидент 24.10.2026): провайдер может вернуть
        // finish_reason=length (дефолтный кап/фильтр). Тихо отдавать обрезанный
        // текст downstream нельзя — воркер уйдёт дальше с полуфабрикатом.
        // Контракт границы: CLOUD_LENGTH_RETRIES_MAX + 1 попыток, затем Err.
        let mut final_result = None;
        for attempt in 0..=CLOUD_LENGTH_RETRIES_MAX {
            let started = std::time::Instant::now();
            // Счётчик = «роутер вернул полезный ответ». Ok стрима и «пустой успех»
            // (HTTP 200 без данных — был подтверждён обмен) засчитываются; ошибке
            // HTTP, внутреннему error-кадру и мусорному стриму — нет. Для «пустого
            // успеха» правда в том, что квота МОГЛА быть списана — это оговорено
            // в warn-логе рядом со счётчиком.
            let attempt_result = match client::chat_completion_stream_result_cancellable(
                &self.endpoint.base_url,
                self.endpoint.api_key.as_deref(),
                &request,
                |delta| {
                    if !delta.content.is_empty() {
                        stream_cb(delta.content);
                    }
                    if !delta.reasoning.is_empty() {
                        stream_cb(delta.reasoning);
                    }
                },
                cancel_flag.clone(),
            ) {
                Ok(result) => {
                    log_cb(format!(
                        "☁️ {}: ответ целиком получен за {:.0} с",
                        self.endpoint.router_label,
                        started.elapsed().as_secs_f32()
                    ));
                    result
                }
                Err(CloudStreamError::EmptySuccess { frames }) => {
                    // Провайдер формально ответил 200, но контента не было (инцидент
                    // 18.10.2026: ×5 пустых 200 у validator). Структурно невозможный
                    // раньше пустой Ok пофиксен на уровне плагина (client.rs
                    // `classify_sse_result`) — сюда попадает классифицированный Err.
                    let total = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
                    log_cb(format!(
                        "☁️ [cloud-counter] Пустой успех (HTTP 200 без данных, кадров {frames}) — засчитано запросов к облаку: {}. Квота могла быть списана.",
                        total
                    ));
                    log::warn!(
                        "☁️ [cloud-counter] EmptySuccess (кадров {frames}) — квота могла быть списана (маркер {})",
                        CLOUD_EMPTY_STREAM_MARKER
                    );
                    return Err(CloudStreamError::EmptySuccess { frames }.to_string());
                }
                Err(CloudStreamError::Truncated { partial_chars }) => {
                    // Обмен состоялся и часть ответа реально пришла (инцидент
                    // 25.10.2026: terminated-стримы роутера) — квота списана
                    // почти наверняка, счётчик обязан это отражать. Тихо
                    // обрезанный текст downstream не проходит.
                    let total = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
                    log_cb(format!(
                        "☁️ [cloud-counter] Ответ оборван провайдером на середине ({partial_chars} симв.) — засчитано запросов к облаку: {}. Квота могла быть списана.",
                        total
                    ));
                    log::warn!(
                        "☁️ [cloud-counter] Truncated ({partial_chars} симв.) — квота могла быть списана (маркер {})",
                        CLOUD_TRUNCATED_MARKER
                    );
                    return Err(CloudStreamError::Truncated { partial_chars }.to_string());
                }
                Err(error) => {
                    let elapsed = started.elapsed();
                    match &error {
                        CloudStreamError::TimedOut { idle_secs, phase } => {
                            log::warn!(
                                "☁️ таймаут тишины: шлюз не откликался ≥{} с (фаза: {}), ожидание длилось {:.0} с",
                                idle_secs,
                                phase,
                                elapsed.as_secs_f32()
                            );
                            log_cb(format!(
                                "☁️ [cloud-timeout] Молчание больше порога тишины ({} с, фаза: {}). Ретрай — по решению оркестратора.",
                                idle_secs, phase
                            ));
                        }
                        CloudStreamError::Cancelled { phase } => {
                            log::info!(
                                "☁️ запрос прерван пользователем (фаза: {}), {:.0} с ожидания",
                                phase,
                                elapsed.as_secs_f32()
                            );
                        }
                        _ => {}
                    }
                    log_cb(format!(
                        "☁️ [cloud-counter] Ответ от облака не получен — запрос НЕ засчитан: {}",
                        error
                    ));
                    return Err(error.to_string());
                }
            };
            let total = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
            // Телеметрия ПОСЛЕ разбора (логирование после трансформации):
            // если провайдер отдал обрезанный/подозрительный ответ — причина станет
            // видимой из last_logs.txt без дополнительных расследований.
            log_cb(format!(
                "☁️ stream: content={} симв, reasoning={} симв, tool_calls={}, finish_reason={}",
                attempt_result.content.chars().count(),
                attempt_result.reasoning.chars().count(),
                attempt_result.tool_calls.len(),
                if attempt_result.finish_reason.is_empty() {
                    "< отсутствует >".to_string()
                } else {
                    attempt_result.finish_reason.clone()
                }
            ));
            log_cb(format!(
                "☁️ [cloud-counter] Засчитано запросов к облаку за этот чат: {}",
                total
            ));
            if attempt_result.finish_reason == "length" {
                if attempt < CLOUD_LENGTH_RETRIES_MAX {
                    log_cb(format!(
                        "☁️ [cloud-length-gate] ответ обрезан лимитом длины (попытка {}/{}), повторяю запрос",
                        attempt + 1,
                        CLOUD_LENGTH_RETRIES_MAX + 1
                    ));
                    continue;
                }
                log::warn!(
                    "☁️ [cloud-length-gate] провайдер {} раз(а) вернул finish_reason=length — отдаю ошибку вместо обрезанного текста",
                    CLOUD_LENGTH_RETRIES_MAX + 1
                );
                return Err(format!(
                    "☁️ провайдер {} раз(а) обрезал ответ по лимиту длины (finish_reason=length) — полный ответ недоступен",
                    CLOUD_LENGTH_RETRIES_MAX + 1
                ));
            }
            final_result = Some(attempt_result);
            break;
        }
        // Инвариант цикла: выход возможен только через Some+break или ранний Err.
        let result = final_result.expect("цикл длины обязан вернуть результат или ошибку");
        progress_cb(1.0, "done");
        let tool_calls: Vec<ToolCall> = result
            .tool_calls
            .into_iter()
            .map(|call| ToolCall {
                id: call.id,
                name: call.name,
                arguments: call.arguments,
            })
            .collect();
        // Каналы не смешиваются (PRP 08.11.2026, сессия 1794147772526): по
        // контракту GenerationResult `text` — только видимый ответ, думатель
        // живёт отдельным полем `reasoning`. Прежняя безусловная склейка
        // «reasoning + content» уводила размышления в сообщение юзеру —
        // clean_thought_tags срезает только тегированные блоки, у склейки
        // тегов нет. Исключение — deepseek-класс, спрятавший ответ ЦЕЛИКОМ
        // в reasoning_content при пустом content (см. workflow_engine/nodes.rs):
        // тогда ответом считается reasoning, иначе downstream получает
        // пустой text.
        let text = if result.content.trim().is_empty() {
            result.reasoning.clone()
        } else {
            result.content
        };
        Ok(GenerationResult {
            text,
            stop_reason: if tool_calls.is_empty() {
                result.finish_reason
            } else {
                "tool_calls".to_string()
            },
            reasoning: result.reasoning,
            tool_calls,
            metrics: Default::default(),
        })
    }
}

/// E2 (PRP 261128_0153): «телефон как пульт к ПК».
///
/// Прямой клиент OpenAI-совместимого API на компьютере в той же сети
/// (llama-server, LM Studio, Ollama). Работает на ВСЕХ платформах: это чистый
/// HTTP через reqwest (rustls), без процессов, Node и плагинов — поэтому
/// режим доступен и на Android, где ни локального движка, ни cloud-routers нет.
///
/// Грамматики нет (`supports_grammar() == false`): чужой сервер GBNF не
/// принимает. Механизмы, которым грамматика обязательна, обязаны это спросить.
struct RemoteHostEngine {
    /// Base URL как задан в конфиге (нормализуется на вызове).
    base_url: String,
    /// Модель на удалённом сервере (имя после `remote:`).
    model: String,
    api_key: Option<String>,
    stream_cb: Arc<dyn Fn(String) + Send + Sync>,
    pending_tools: Mutex<Option<Vec<ToolDefinition>>>,
}

/// Хвост `/v1` не дублируется: принимаем `http://host:8080` и `.../v1`.
/// Возвращает base для склейки `{base}/chat/completions`.
fn remote_api_base(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// Блокирующее исполнение async-футуры из синхронного движкового API —
/// тот же приём, что в plugin-cloud-routers (block_in_place внутри tokio,
/// собственный рантайм вне его). Нужен, потому что `LlmEngine::generate_*`
/// синхронные, а reqwest — async.
fn remote_block_on<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(fut)),
        Err(_) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("Не удалось создать tokio-рантайм: {e}"))?;
            runtime.block_on(fut)
        }
    }
}

impl RemoteHostEngine {
    #[allow(clippy::too_many_arguments)]
    fn generate<F, L>(
        &self,
        messages: &[LlmMessage],
        max_tokens: usize,
        params: &ModelParams,
        tool_choice: Option<&str>,
        tools: Option<Vec<ToolDefinition>>,
        attachments: Option<&[ChatAttachment]>,
        cancel_flag: Option<Arc<AtomicBool>>,
        mut progress_cb: F,
        log_cb: L,
    ) -> Result<GenerationResult, String>
    where
        F: FnMut(f32, &str),
        L: Fn(String),
    {
        if let Some(flag) = cancel_flag.as_ref() {
            if flag.load(Ordering::SeqCst) {
                return Err("Прервано пользователем".to_string());
            }
        }
        // Инвариант wire-формы (тот же, что на облачной границе): tool_choice
        // без непустого tools[] — невалидный запрос по контракту OpenAI.
        let tools = tools.filter(|items| !items.is_empty());
        let tool_choice = if tools.is_some() { tool_choice } else { None };

        let mut wire_messages: Vec<serde_json::Value> = messages
            .iter()
            .map(|message| {
                let mut item = serde_json::json!({
                    "role": message.role,
                    "content": message.content,
                });
                if let Some(calls) = message.tool_calls.as_ref() {
                    item["tool_calls"] = serde_json::Value::Array(calls.clone());
                }
                if let Some(id) = message.tool_call_id.as_ref() {
                    item["tool_call_id"] = serde_json::Value::String(id.clone());
                }
                item
            })
            .collect();
        if let Some(items) = attachments.filter(|items| !items.is_empty()) {
            let mut parts = Vec::with_capacity(items.len() + 1);
            let last_user = wire_messages
                .iter()
                .rposition(|m| m["role"] == serde_json::json!("user"));
            if let Some(index) = last_user {
                if let Some(text) = wire_messages[index]["content"].as_str() {
                    parts.push(serde_json::json!({"type": "text", "text": text}));
                }
            }
            for attachment in items {
                parts.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": {"url": attachment_data_url(attachment)?}
                }));
            }
            if let Some(index) = last_user {
                wire_messages[index]["content"] = serde_json::Value::Array(parts);
            } else {
                wire_messages.push(serde_json::json!({
                    "role": "user",
                    "content": serde_json::Value::Array(parts),
                }));
            }
        }

        let mut body = serde_json::json!({
            "model": self.model,
            "messages": wire_messages,
            "temperature": params.temperature,
            "top_p": params.top_p,
            "stream": true,
        });
        // `max_tokens` не передаём: у thinking-моделей он накрывает мысли и ответ
        // вместе (инцидент 24.10.2026, AGENTS.md §1). Для remote-хоста это тем
        // важнее — бюджет чужого сервера нам неизвестен.
        let _ = max_tokens;
        if let Some(items) = tools {
            let serialized = items
                .into_iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Не удалось сериализовать tools: {e}"))?;
            body["tools"] = serde_json::Value::Array(serialized);
            if let Some(choice) = tool_choice {
                body["tool_choice"] = serde_json::Value::String(choice.to_string());
            }
        }

        let url = format!("{}/chat/completions", remote_api_base(&self.base_url));
        log_cb(format!(
            "📡 ПК-хост {}: один вызов модели «{}»",
            self.base_url, self.model
        ));
        let stream_cb = self.stream_cb.clone();
        let api_key = self.api_key.clone();
        let cancel = cancel_flag.clone();
        let started = std::time::Instant::now();

        let collected = remote_block_on(async move {
            let client = reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|e| format!("Не удалось создать HTTP-клиент: {e}"))?;
            let mut request = client.post(&url).json(&body);
            if let Some(key) = api_key.as_deref() {
                request = request.bearer_auth(key);
            }
            let response = request
                .send()
                .await
                .map_err(|e| format!("ПК-хост недоступен ({}): {e}", url))?;
            let status = response.status();
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                return Err(format!(
                    "ПК-хост ответил HTTP {status}: {}",
                    text.chars().take(500).collect::<String>()
                ));
            }
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            let mut content = String::new();
            let mut reasoning = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut finish_reason = String::new();
            let mut first_token_at: Option<std::time::Instant> = None;

            while let Some(chunk) = stream.next().await {
                if let Some(flag) = cancel.as_ref() {
                    if flag.load(Ordering::SeqCst) {
                        return Err("Прервано пользователем".to_string());
                    }
                }
                let chunk = chunk.map_err(|e| format!("Обрыв стрима ПК-хоста: {e}"))?;
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                // SSE: события разделены пустой строкой, строки данных — `data: `.
                while let Some(boundary) = buffer.find("\n\n") {
                    let event: String = buffer.drain(..boundary + 2).collect();
                    for line in event.lines() {
                        let Some(payload) = line.strip_prefix("data:") else {
                            continue;
                        };
                        let payload = payload.trim();
                        if payload.is_empty() || payload == "[DONE]" {
                            continue;
                        }
                        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(payload) else {
                            continue;
                        };
                        if let Some(choice) = parsed["choices"].get(0) {
                            if let Some(reason) = choice["finish_reason"].as_str() {
                                finish_reason = reason.to_string();
                            }
                            let delta = &choice["delta"];
                            if let Some(text) = delta["content"].as_str() {
                                if !text.is_empty() {
                                    if first_token_at.is_none() {
                                        first_token_at = Some(std::time::Instant::now());
                                    }
                                    content.push_str(text);
                                    stream_cb(text.to_string());
                                }
                            }
                            if let Some(think) = delta["reasoning_content"].as_str() {
                                reasoning.push_str(think);
                            }
                            if let Some(calls) = delta["tool_calls"].as_array() {
                                for call in calls {
                                    let index = call["index"].as_u64().unwrap_or(0) as usize;
                                    if tool_calls.len() <= index {
                                        tool_calls.push(ToolCall::default());
                                    }
                                    let slot = &mut tool_calls[index];
                                    if let Some(id) = call["id"].as_str() {
                                        slot.id = id.to_string();
                                    }
                                    if let Some(name) = call["function"]["name"].as_str() {
                                        slot.name.push_str(name);
                                    }
                                    if let Some(args) = call["function"]["arguments"].as_str() {
                                        slot.arguments.push_str(args);
                                    }
                                }
                            }
                        }
                    }
                }
                let elapsed = started.elapsed().as_secs_f32();
                // Прогресс без знания общего объёма: асимптотическая оценка,
                // чтобы UI-индикатор не замирал на нуле.
                progress_cb((1.0 - (-elapsed / 20.0).exp()).min(0.95), &content);
            }
            let elapsed = started.elapsed();
            let ttft = first_token_at
                .map(|at| at.duration_since(started).as_secs_f64())
                .unwrap_or(0.0);
            Ok((content, reasoning, tool_calls, finish_reason, ttft, elapsed))
        })?;

        let (content, reasoning, tool_calls, finish_reason, ttft, elapsed) = collected;
        let text = if content.trim().is_empty() && !reasoning.trim().is_empty() {
            reasoning.clone()
        } else {
            content
        };
        if text.trim().is_empty() && tool_calls.is_empty() {
            return Err(format!(
                "ПК-хост {} вернул пустой ответ (finish_reason={})",
                self.base_url,
                if finish_reason.is_empty() { "?" } else { &finish_reason }
            ));
        }
        let generated_tokens = (text.chars().count() / 4) as u32;
        // Считаем ДО перемещения в структуру: `reasoning` уходит в поле
        // результата, а метрика — производное от того же текста.
        let reasoning_tokens = (reasoning.chars().count() / 4) as u32;
        Ok(GenerationResult {
            text,
            stop_reason: if tool_calls.is_empty() {
                if finish_reason.is_empty() {
                    "stop".to_string()
                } else {
                    finish_reason
                }
            } else {
                "tool_calls".to_string()
            },
            reasoning,
            tool_calls,
            metrics: LlmMetrics {
                generated_tokens,
                reasoning_tokens,
                predicted_per_second: if elapsed.as_secs_f64() > 0.0 {
                    generated_tokens as f64 / elapsed.as_secs_f64()
                } else {
                    0.0
                },
                ttft_sec: ttft,
                elapsed_sec: elapsed.as_secs_f64(),
                ..Default::default()
            },
        })
    }
}

pub struct LlmEngine {
    backend: LlmBackend,
}

enum LlmBackend {
    Local(LlamaEngine),
    /// Облачный роутер (G3): на desktop — внешний процесс, на Android —
    /// встроенный in-process gateway. Конструктор доступен обеим платформам.
    Cloud(CloudEngine),
    /// E2 (PRP 261128_0153): ПК-хост в локальной сети (OpenAI-совместимый
    /// API). Кросс-платформенный: чистый HTTP, доступен и на Android.
    RemoteHost(RemoteHostEngine),
    /// Android/iOS: ни локального движка, ни облака на платформе нет — все
    /// методы честно отказывают с этой причиной (C4).
    /// Молчаливых заглушек нет: каждая генерация возвращает Err(reason).
    Unavailable { reason: String },
}

impl LlmEngine {
    pub fn local(engine: LlamaEngine) -> Self {
        Self {
            backend: LlmBackend::Local(engine),
        }
    }

    /// G3: облачный бэкенд доступен на всех платформах — на Android endpoint
    /// указывает на встроенный in-process gateway (G2).
    pub fn cloud(
        endpoint: CloudEndpoint,
        model: String,
        stream_cb: Arc<dyn Fn(String) + Send + Sync>,
        requests: Arc<AtomicU64>,
    ) -> Self {
        Self {
            backend: LlmBackend::Cloud(CloudEngine {
                endpoint,
                model,
                stream_cb,
                pending_tools: Mutex::new(None),
                requests,
            }),
        }
    }

    /// Android/iOS: конструктор честного отсутствия бэкенда (C4). Причина
    /// возвращается всеми генерациями как Err — тихих заглушек нет (§0.7).
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            backend: LlmBackend::Unavailable {
                reason: reason.into(),
            },
        }
    }

    pub fn is_cloud(&self) -> bool {
        matches!(
            self.backend,
            LlmBackend::Cloud(_) | LlmBackend::RemoteHost(_) | LlmBackend::Unavailable { .. }
        )
    }

    /// E2: конструктор ПК-хоста («телефон как пульт»). Чистый HTTP, поэтому
    /// доступен на всех платформах.
    pub fn remote_host(
        base_url: String,
        model: String,
        api_key: Option<String>,
        stream_cb: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self {
            backend: LlmBackend::RemoteHost(RemoteHostEngine {
                base_url,
                model,
                api_key,
                stream_cb,
                pending_tools: Mutex::new(None),
            }),
        }
    }

    /// Умеет ли движок ПРИНУДИТЕЛЬНО ограничивать форму ответа (GBNF/JSON-schema).
    ///
    /// Локальный llama-server — да. Облачный роутер — нет: у него нет поля
    /// грамматики в запросе, `set_grammar` для него no-op. Любой механизм,
    /// который держится на принудительной грамматике (двухфазное мышление,
    /// JSON-повтор Phase 2, финальный вердиктный проход), ОБЯЗАН спросить это
    /// здесь. Иначе он молча превращается в платный повтор без механизма —
    /// именно так в облаке появился второй запрос на агента.
    pub fn supports_grammar(&self) -> bool {
        match &self.backend {
            LlmBackend::Local(_) => true,
            LlmBackend::Cloud(_) => false,
            LlmBackend::RemoteHost(_) => false,
            LlmBackend::Unavailable { .. } => false,
        }
    }

    pub fn model_path(&self) -> &str {
        match &self.backend {
            LlmBackend::Local(engine) => &engine.model_path,
            LlmBackend::Cloud(engine) => &engine.model,
            LlmBackend::RemoteHost(engine) => &engine.model,
            LlmBackend::Unavailable { .. } => "",
        }
    }

    /// Активный слот движка (SSOT — `engine.slot()` плагина). После
    /// mid-turn step-up (C6) слот растёт — старое plain-поле
    /// `global_ctx_limit` расходилось с реальностью (спец 21.11.2026,
    /// 07-ответ.md): чтение только через слот.
    pub fn global_ctx_limit(&self) -> u32 {
        match &self.backend {
            LlmBackend::Local(engine) => engine.slot(),
            LlmBackend::Cloud(_) => 128_000,
            LlmBackend::RemoteHost(_) => 128_000,
            LlmBackend::Unavailable { .. } => 0,
        }
    }

    /// Железный потолок контекста (PRP 26.11.20 C1): min(VRAM-инверсии,
    /// RAM-инверсии) на окно запроса, посчитан префлайтом плагина до спавна.
    /// Бюджет компакции хоста считается от НЕГО, а не от активного слота:
    /// слот может быть ниже потолка (тир-селекция ради экономии VRAM) —
    /// усечение истории из-за слота ломало бы данные задания. Переполнение
    /// слота лечит step-up движка (C6), а не компакция. Guard 0 (путь без
    /// префлайта) — fallback на фактический слот.
    pub fn hardware_ctx_limit(&self) -> u32 {
        match &self.backend {
            LlmBackend::Local(engine) => {
                let hw = engine.hardware_ctx_limit;
                if hw > 0 { hw } else { engine.slot() }
            }
            LlmBackend::Cloud(_) => 128_000,
            LlmBackend::RemoteHost(_) => 128_000,
            LlmBackend::Unavailable { .. } => 0,
        }
    }

    pub fn get_tokens_count(
        &self,
        messages: &[LlmMessage],
        format_type: &str,
    ) -> Result<usize, String> {
        match &self.backend {
            LlmBackend::Local(engine) => engine.get_tokens_count(messages, format_type),
            LlmBackend::Cloud(_) | LlmBackend::RemoteHost(_) | LlmBackend::Unavailable { .. } => {
                Ok(messages
                    .iter()
                    .map(|message| message.content.chars().count() / 2 + 4)
                    .sum())
            }
        }
    }

    pub fn engine_mode(&self) -> String {
        match &self.backend {
            LlmBackend::Local(engine) => engine.engine_mode(),
            LlmBackend::Cloud(_) => "cloud".to_string(),
            LlmBackend::RemoteHost(_) => "remote".to_string(),
            LlmBackend::Unavailable { .. } => "unavailable".to_string(),
        }
    }

    pub fn tok_per_sec(&self) -> f64 {
        match &self.backend {
            LlmBackend::Local(engine) => engine.tok_per_sec(),
            LlmBackend::Cloud(_) => 0.0,
            LlmBackend::RemoteHost(_) => 0.0,
            LlmBackend::Unavailable { .. } => 0.0,
        }
    }

    pub fn engine_mode_detail(&self) -> String {
        match &self.backend {
            LlmBackend::Local(engine) => engine.engine_mode_detail(),
            LlmBackend::Cloud(engine) => engine.endpoint.router_label.clone(),
            LlmBackend::RemoteHost(engine) => {
                format!("ПК-хост: {}", engine.base_url)
            }
            LlmBackend::Unavailable { reason } => reason.clone(),
        }
    }

    /// Активный движковый потолок размышления в токенах (`--reasoning-budget`);
    /// 0 = размышление отдельно не ограничено. Спрашиваем У ДВИЖКА, а не читаем
    /// конфиг: фолбэки цикла запуска могут отключить reasoning-флаги, и тогда
    /// конфигурационный кап недействителен. Облако — 0: `max_tokens` на wire
    /// не передаётся, мысли облачных thinking-моделей не лимитятся (см. AGENTS.md §1).
    pub fn reasoning_budget(&self) -> u32 {
        match &self.backend {
            LlmBackend::Local(engine) => engine.reasoning_budget(),
            LlmBackend::Cloud(_) => 0,
            LlmBackend::RemoteHost(_) => 0,
            LlmBackend::Unavailable { .. } => 0,
        }
    }

    pub fn is_alive(&self) -> bool {
        match &self.backend {
            LlmBackend::Local(engine) => engine.is_alive(),
            LlmBackend::Cloud(_) => true,
            LlmBackend::RemoteHost(_) => true,
            LlmBackend::Unavailable { .. } => false,
        }
    }

    pub fn is_multimodal(&self) -> bool {
        match &self.backend {
            LlmBackend::Local(engine) => engine.is_multimodal(),
            LlmBackend::Cloud(_) => false,
            LlmBackend::RemoteHost(_) => false,
            LlmBackend::Unavailable { .. } => false,
        }
    }

    pub fn set_grammar(&self, spec: Option<GrammarSpec>) {
        match &self.backend {
            LlmBackend::Local(engine) => engine.set_grammar(spec),
            _ => {}
        }
    }

    pub fn set_tools(&self, tools: Option<Vec<ToolDefinition>>) {
        match &self.backend {
            LlmBackend::Local(engine) => engine.set_tools(tools),
            LlmBackend::Cloud(engine) => {
                *engine.pending_tools.lock().expect("cloud tools lock poisoned") = tools;
            }
            LlmBackend::RemoteHost(engine) => {
                *engine
                    .pending_tools
                    .lock()
                    .expect("remote host tools lock poisoned") = tools;
            }
            LlmBackend::Unavailable { .. } => {}
        }
    }

    pub fn generate_chat<F, L>(
        &self,
        messages: &[LlmMessage],
        max_tokens: usize,
        params: &ModelParams,
        format_type: &str,
        disable_reasoning: bool,
        cancel_flag: Arc<AtomicBool>,
        ctx_label: &str,
        tool_choice: Option<&str>,
        progress_cb: F,
        log_cb: L,
    ) -> Result<GenerationResult, String>
    where
        F: FnMut(f32, &str),
        L: Fn(String),
    {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err("Прервано пользователем".to_string());
        }
        match &self.backend {
            LlmBackend::Local(engine) => engine.generate_chat(
                messages,
                max_tokens,
                params,
                format_type,
                disable_reasoning,
                cancel_flag,
                ctx_label,
                tool_choice,
                progress_cb,
                log_cb,
            ),
            LlmBackend::Cloud(engine) => {
                let tools = engine
                    .pending_tools
                    .lock()
                    .expect("cloud tools lock poisoned")
                    .take();
                engine.generate(
                    messages,
                    max_tokens,
                    params,
                    tool_choice,
                    tools,
                    None,
                    Some(cancel_flag),
                    progress_cb,
                    log_cb,
                )
            }
            LlmBackend::RemoteHost(engine) => {
                let tools = engine
                    .pending_tools
                    .lock()
                    .expect("remote host tools lock poisoned")
                    .take();
                engine.generate(
                    messages,
                    max_tokens,
                    params,
                    tool_choice,
                    tools,
                    None,
                    Some(cancel_flag),
                    progress_cb,
                    log_cb,
                )
            }
            LlmBackend::Unavailable { reason } => Err(reason.clone()),
        }
    }

    pub fn run_chat_completions<F, L>(
        &self,
        messages: &[LlmMessage],
        attachments: Option<&[ChatAttachment]>,
        max_tokens: usize,
        params: &ModelParams,
        stop_words: &[String],
        grammar: Option<GrammarSpec>,
        disable_reasoning: bool,
        cancel_flag: Arc<AtomicBool>,
        ctx_label: &str,
        tool_choice: Option<&str>,
        tools: Option<&[ToolDefinition]>,
        progress_cb: F,
        log_cb: L,
    ) -> Result<GenerationResult, String>
    where
        F: FnMut(f32, &str),
        L: Fn(String),
    {
        let materialized_attachments = if matches!(self.backend, LlmBackend::Local(_)) {
            materialize_attachments(attachments)?
        } else {
            None
        };
        match &self.backend {
            LlmBackend::Local(engine) => engine.run_chat_completions(
                messages,
                materialized_attachments.as_deref(),
                max_tokens,
                params,
                stop_words,
                grammar,
                disable_reasoning,
                cancel_flag,
                ctx_label,
                tool_choice,
                tools,
                progress_cb,
                log_cb,
            ),
            LlmBackend::Cloud(engine) => {
                if cancel_flag.load(Ordering::SeqCst) {
                    return Err("Прервано пользователем".to_string());
                }
                let _ = (stop_words, grammar, disable_reasoning, ctx_label);
                engine.generate(
                    messages,
                    max_tokens,
                    params,
                    tool_choice,
                    tools.map(|items| items.to_vec()),
                    attachments,
                    Some(cancel_flag),
                    progress_cb,
                    log_cb,
                )
            }
            LlmBackend::RemoteHost(engine) => {
                if cancel_flag.load(Ordering::SeqCst) {
                    return Err("Прервано пользователем".to_string());
                }
                let _ = (stop_words, grammar, disable_reasoning, ctx_label);
                engine.generate(
                    messages,
                    max_tokens,
                    params,
                    tool_choice,
                    tools.map(|items| items.to_vec()),
                    attachments,
                    Some(cancel_flag),
                    progress_cb,
                    log_cb,
                )
            }
            LlmBackend::Unavailable { reason } => Err(reason.clone()),
        }
    }

    pub fn generate_chat_multimodal<F, L>(
        &self,
        _messages: &[LlmMessage],
        _attachments: &[ChatAttachment],
        _max_tokens: usize,
        _params: &ModelParams,
        _format_type: &str,
        _cancel_flag: Arc<AtomicBool>,
        _ctx_label: &str,
        _tool_choice: Option<&str>,
        _progress_cb: F,
        _log_cb: L,
    ) -> Result<GenerationResult, String>
    where
        F: FnMut(f32, &str),
        L: Fn(String),
    {
        let materialized_attachments = materialize_attachments(Some(_attachments))?;
        match &self.backend {
            LlmBackend::Local(engine) => engine.generate_chat_multimodal(
                _messages,
                materialized_attachments.as_deref().unwrap_or_default(),
                _max_tokens,
                _params,
                _format_type,
                _cancel_flag,
                _ctx_label,
                _tool_choice,
                _progress_cb,
                _log_cb,
            ),
            LlmBackend::Cloud(engine) => {
                let tools = engine
                    .pending_tools
                    .lock()
                    .expect("cloud tools lock poisoned")
                    .take();
                engine.generate(
                    _messages,
                    _max_tokens,
                    _params,
                    _tool_choice,
                    tools,
                    Some(_attachments),
                    Some(_cancel_flag),
                    _progress_cb,
                    _log_cb,
                )
            }
            LlmBackend::RemoteHost(engine) => {
                let tools = engine
                    .pending_tools
                    .lock()
                    .expect("remote host tools lock poisoned")
                    .take();
                engine.generate(
                    _messages,
                    _max_tokens,
                    _params,
                    _tool_choice,
                    tools,
                    Some(_attachments),
                    Some(_cancel_flag),
                    _progress_cb,
                    _log_cb,
                )
            }
            LlmBackend::Unavailable { reason } => Err(reason.clone()),
        }
    }

    pub fn suspend_for_external_compute(&self) -> bool {
        match &self.backend {
            LlmBackend::Local(engine) => engine.suspend_for_external_compute(),
            LlmBackend::Cloud(_) => false,
            LlmBackend::RemoteHost(_) => false,
            LlmBackend::Unavailable { .. } => false,
        }
    }

    pub fn resume_after_external_compute(&self) -> Result<(), String> {
        match &self.backend {
            LlmBackend::Local(engine) => engine.resume_after_external_compute(),
            LlmBackend::Cloud(_) => Ok(()),
            LlmBackend::RemoteHost(_) => Ok(()),
            LlmBackend::Unavailable { reason } => Err(reason.clone()),
        }
    }
}

// Cloud-тесты живут на HTTP-моках plugin_cloud_routers — desktop-only (C3).
#[cfg(all(test, not(mobile)))]
mod tests {
    use super::*;

    #[test]
    fn cloud_backend_has_no_local_multimodal_or_vram_mode() {
        let engine = LlmEngine::cloud(
            CloudEndpoint {
                base_url: "http://127.0.0.1:20128".to_string(),
                api_key: None,
                router_label: "Gateway".to_string(),
            },
            "combo".to_string(),
            Arc::new(|_| {}),
            Arc::new(AtomicU64::new(0)),
        );
        assert!(engine.is_cloud());
        assert_eq!(engine.model_path(), "combo");
        // Облако не умеет принуждать форму ответа — на этой capability держатся
        // все решения оркестратора про грамматикозависимые механизмы.
        assert!(!engine.supports_grammar());
        assert!(!engine.is_multimodal());
        assert_eq!(engine.engine_mode(), "cloud");
        assert_eq!(engine.engine_mode_detail(), "Gateway");
        assert_eq!(engine.tok_per_sec(), 0.0);
    }

    /// Бейдж движка в чате обязан показывать ФАКТИЧЕСКОЕ имя роутера
    /// (жалоба владельца 10.11.26: было «9Router» при подключении через Gateway).
    #[test]
    fn engine_mode_detail_shows_actual_router_label() {
        let engine = LlmEngine::cloud(
            CloudEndpoint {
                base_url: "http://127.0.0.1:20128".to_string(),
                api_key: None,
                router_label: "9Router".to_string(),
            },
            "combo".to_string(),
            Arc::new(|_| {}),
            Arc::new(AtomicU64::new(0)),
        );
        assert_eq!(engine.engine_mode_detail(), "9Router");
    }

    /// Конструктор облачного движка для тестов счётчика: считает только то,
    /// что реально ушло в роутер.
    fn cloud_with_counter(base_url: &str, counter: Arc<AtomicU64>) -> LlmEngine {
        LlmEngine::cloud(
            CloudEndpoint {
                base_url: base_url.to_string(),
                api_key: None,
                router_label: "9Router".to_string(),
            },
            "combo".to_string(),
            Arc::new(|_| {}),
            counter,
        )
    }

    fn one_user_message() -> Vec<LlmMessage> {
        vec![LlmMessage {
            role: "user".to_string(),
            content: "привет".to_string(),
            ..Default::default()
        }]
    }

    /// Ответ не получен (порт закрыт) → квота не потрачена, счётчик НЕ растёт.
    #[test]
    fn cloud_request_without_response_is_not_counted() {
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter("http://127.0.0.1:1", counter.clone());

        let result = engine.run_chat_completions(
            &one_user_message(),
            None,
            16,
            &ModelParams::default(),
            &[],
            None,
            false,
            Arc::new(AtomicBool::new(false)),
            "test",
            None,
            None,
            |_, _: &str| {},
            |_: String| {},
        );

        assert!(result.is_err(), "закрытый порт обязан дать ошибку");
        assert_eq!(counter.load(Ordering::Relaxed), 0, "неотвеченный запрос не засчитывается");
    }

    fn serve_cloud_body(body: &'static str) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut sink = [0u8; 4096];
            let _ = stream.read(&mut sink);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (addr, server)
    }

    fn run_cloud(engine: &LlmEngine) -> Result<GenerationResult, String> {
        run_cloud_with(engine, None, None)
    }

    /// Вариант `run_cloud` с явными tool_choice/tools (для GP2 — wire-инвариант).
    fn run_cloud_with(
        engine: &LlmEngine,
        tool_choice: Option<&str>,
        tools: Option<Vec<ToolDefinition>>,
    ) -> Result<GenerationResult, String> {
        engine.run_chat_completions(
            &one_user_message(),
            None,
            16,
            &ModelParams::default(),
            &[],
            None,
            false,
            Arc::new(AtomicBool::new(false)),
            "test",
            tool_choice,
            tools.as_deref(),
            |_, _: &str| {},
            |_: String| {},
        )
    }

    /// SSE-стенд, запоминающий фактическое wire-тело запроса: читает заголовки,
    /// потом ровно Content-Length (read-until-0 завис бы — соединение
    /// держится открытым в ожидании ответа).
    fn serve_cloud_capture(
        body: &'static str,
    ) -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<()>,
        Arc<Mutex<String>>,
    ) {
        let capture = Arc::new(Mutex::new(String::new()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let cap = capture.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            *cap.lock().expect("capture lock") = read_request_wire_body(&mut stream);
            write_sse_response(&mut stream, body);
        });
        (addr, server, capture)
    }

    /// SSE-стенд на несколько ПОСЛЕДОВАТЕЛЬНЫХ соединений: каждое новое
    /// соединение получает своё тело из списка по порядку; wire-тела всех
    /// запросов запоминаются в порядке прихода (для гейта finish_reason=length).
    fn serve_cloud_capture_seq(
        bodies: &'static [&'static str],
    ) -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<()>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let capture: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let cap = capture.clone();
        let server = std::thread::spawn(move || {
            for body in bodies {
                let (mut stream, _) = listener.accept().expect("accept");
                cap.lock()
                    .expect("capture lock")
                    .push(read_request_wire_body(&mut stream));
                write_sse_response(&mut stream, body);
            }
        });
        (addr, server, capture)
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || haystack.len() < needle.len() {
            return None;
        }
        (0..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
    }

    /// Читает один HTTP-запрос из сокета и возвращает wire-тело (заголовки +
    /// ровно Content-Length — соединение держится открытым в ожидании ответа).
    fn read_request_wire_body(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut target: Option<usize> = None; // конец тела: header_end + content_len
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if target.is_none() {
                if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]);
                    let len = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        });
                    target = len.map(|len| pos + 4 + len);
                }
            }
            if target.is_some_and(|t| buf.len() >= t) {
                break;
            }
        }
        let body_start = find_bytes(&buf, b"\r\n\r\n")
            .map(|pos| pos + 4)
            .unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[body_start..]).to_string()
    }

    /// Отвечает SSE-кадром 200 с переданным телом.
    fn write_sse_response(stream: &mut std::net::TcpStream, body: &str) {
        use std::io::Write;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    /// «Пустой успех» (HTTP 200 без данных — инцидент 18.10.2026) — обмен с
    /// роутером состоялся: счётчик растёт ровно на один запрос, а в тексте
    /// ошибки обязан быть машиночитаемый маркер класса.
    #[test]
    fn cloud_empty_success_counted_once_and_surfaces_marker() {
        let (addr, server) = serve_cloud_body("data: [DONE]\n\n");
        let counter = Arc::new(AtomicU64::new(2));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        match result {
            Err(err) => {
                assert!(
                    err.contains(CLOUD_EMPTY_STREAM_MARKER),
                    "в ошибке обязан быть маркер класса: {err}"
                );
            }
            Ok(_) => panic!("пустой успех обязан быть ошибкой (инвариант G5)"),
        }
        assert_eq!(
            counter.load(Ordering::Relaxed),
            3,
            "обмен состоялся — засчитан ровно один запрос"
        );
    }

    /// «Обрыв на середине» (инцидент 25.10.2026): дельты пришли, но стрим
    /// закрылся без [DONE]/finish_reason — Err с машиночитаемым маркером,
    /// счётчик растёт (обмен и часть ответа были — квота почти наверняка списана).
    #[test]
    fn cloud_truncated_stream_counted_once_and_surfaces_marker() {
        let (addr, server) = serve_cloud_body(
            "data: {\"choices\":[{\"delta\":{\"content\":\"полвина отве\"}}]}\n\n",
        );
        let counter = Arc::new(AtomicU64::new(2));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        match result {
            Err(err) => {
                assert!(
                    err.contains(CLOUD_TRUNCATED_MARKER),
                    "в ошибке обязан быть маркер класса: {err}"
                );
            }
            Ok(_) => panic!("обрыв без признака конца обязан быть ошибкой"),
        }
        assert_eq!(
            counter.load(Ordering::Relaxed),
            3,
            "обмен состоялся — засчитан ровно один запрос"
        );
    }

    /// Каналы reasoning и content не смешиваются (PRP 08.11.2026, сессия
    /// 1794147772526): `text` — только видимый ответ, думатель живёт в
    /// отдельном поле `reasoning` (контракт GenerationResult). Склейка
    /// «reasoning + content» в text уводила размышления прямо в сообщение
    /// юзеру — clean_thought_tags тегированный блок не находит.
    #[test]
    fn cloud_reasoning_channel_stays_out_of_text() {
        let (addr, server) = serve_cloud_body(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"мысль модели\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"видимый ответ\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n",
        );
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        let gen = result.expect("обоих каналов стрим обязан вернуть результат");
        assert_eq!(gen.text, "видимый ответ", "text — только content, без думателя");
        assert_eq!(gen.reasoning, "мысль модели", "думатель — отдельным полем");
    }

    /// Fallback-кейс (deepseek-класс, см. nodes.rs «JSON целиком в блоке
    /// размышлений»): content пуст, весь ответ — в reasoning_content. Тогда
    /// ответом считается reasoning — иначе downstream получает пустой text.
    #[test]
    fn cloud_empty_content_falls_back_to_reasoning() {
        let (addr, server) = serve_cloud_body(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"ответ целиком в думателе\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n",
        );
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        let gen = result.expect("стрим с reasoning обязан вернуть результат");
        assert_eq!(gen.text, "ответ целиком в думателе", "пустой content → ответ из reasoning");
        assert_eq!(gen.reasoning, "ответ целиком в думателе");
    }

    /// Error-кадр внутри 200 — это отказ провайдера: счётчик НЕ растёт
    /// (контракт «не засчитан»), а тело ошибки провайдера видно в тексте.
    #[test]
    fn cloud_error_frame_is_not_counted() {
        let (addr, server) = serve_cloud_body(
            "data: {\"error\":{\"message\":\"You exceeded your current quota\"}}\n\n\
             data: [DONE]\n\n",
        );
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        match result {
            Err(err) => {
                assert!(
                    err.contains("You exceeded your current quota"),
                    "тело ошибки провайдера обязано дойти до текста: {err}"
                );
            }
            Ok(_) => panic!("error-кадр обязан быть ошибкой, а не «успехом с пустым текстом»"),
        }
        assert_eq!(
            counter.load(Ordering::Relaxed),
            0,
            "error-кадр не считается полезным ответом"
        );
    }

    /// GP2 (wire-инвариант, инцидент 20.10.2026): домен хочет
    /// `tool_choice="required"`, но wire-тулов нет → инфра обязан собрать
    /// ВАЛИДНЫЙ запрос: поле `tool_choice` в фактическом теле отсутствует.
    /// Раньше невалидный запрос уходил на провайдер и получал в ответ
    /// мгновенный пустой стрим (validator ×3 «IN 8763 · OUT 0» ≈0.6с).
    #[test]
    fn cloud_request_without_wire_tools_drops_tool_choice() {
        let (addr, server, capture) =
            serve_cloud_capture("data: {\"choices\":[{\"delta\":{\"content\":\"ок\"},\"finish_reason\":\"stop\"}]}\n\n\
                                 data: [DONE]\n\n");
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud_with(&engine, Some("required"), None);
        server.join().ok();

        result.expect("валидная форма запроса обязана пройти");

        let wire = capture.lock().expect("capture lock").clone();
        let value: serde_json::Value =
            serde_json::from_str(&wire).expect("wire-тело обязано быть JSON");
        assert!(
            value.get("tool_choice").is_none(),
            "tool_choice обязан быть снят с wire при отсутствии tools[]: {wire}"
        );
        assert!(value.get("messages").is_some(), "wire: {wire}");
    }

    /// Роутер ответил (локальный SSE-стенд) → запрос засчитан ровно один раз.
    #[test]
    fn cloud_request_with_response_is_counted_once() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut sink = [0u8; 4096];
            let _ = stream.read(&mut sink);
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n\
                        data: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });

        let counter = Arc::new(AtomicU64::new(4));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = engine.run_chat_completions(
            &one_user_message(),
            None,
            16,
            &ModelParams::default(),
            &[],
            None,
            false,
            Arc::new(AtomicBool::new(false)),
            "test",
            None,
            None,
            |_, _: &str| {},
            |_: String| {},
        );
        server.join().ok();

        assert!(result.is_ok(), "ответ стенда должен приниматься: {result:?}");
        assert_eq!(counter.load(Ordering::Relaxed), 5, "засчитан ровно один новый запрос");
    }

    const SSE_STOP_FULL: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"полный ответ\"},\"finish_reason\":\"stop\"}]}\n\n\
                                 data: [DONE]\n\n";
    const SSE_LENGTH_TRUNCATED: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"нач\"},\"finish_reason\":\"length\"}]}\n\n\
                                        data: [DONE]\n\n";

    /// Wire-инвариант бюджета (инцидент 24.10.2026, pattern_finder: OUT 2044 из
    /// бюджета 2048 — видимо 217 символов, мысли съели ответ): поле `max_tokens`
    /// не имеет права появляться на cloud-wire ни в каком виде. Бюджет —
    /// семантика VRAM локального движка, у провайдера лимит не запрашивается.
    #[test]
    fn cloud_request_carries_no_max_tokens() {
        let (addr, server, capture) = serve_cloud_capture(SSE_STOP_FULL);
        let engine = cloud_with_counter(&format!("http://{}", addr), Arc::new(AtomicU64::new(0)));
        let result = run_cloud(&engine);
        server.join().ok();

        result.expect("ответ стенда обязан приниматься");

        let wire = capture.lock().expect("capture lock").clone();
        let value: serde_json::Value =
            serde_json::from_str(&wire).expect("wire-тело обязано быть JSON");
        assert!(
            value.get("max_tokens").is_none(),
            "бюджет генерации обязан отсутствовать на cloud-wire: {wire}"
        );
        assert!(value.get("messages").is_some(), "wire: {wire}");
    }

    /// Гейт длины: первый ответ finish_reason=length (обрыв), повтор уходит тем
    /// же запросом и приносит stop → отдаётся полный текст. Оба запроса
    /// засчитаны (оба списали квоту), на wire ровно два вызова.
    #[test]
    fn cloud_length_finish_is_retried_once_then_accepted() {
        let (addr, server, capture) = serve_cloud_capture_seq(&[SSE_LENGTH_TRUNCATED, SSE_STOP_FULL]);
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        let result = result.expect("повтор после length обязан пройти");
        assert_eq!(result.text, "полный ответ", "обрезанный кусок не склеивается");
        assert_eq!(result.stop_reason, "stop");
        assert_eq!(
            counter.load(Ordering::Relaxed),
            2,
            "засчитаны оба запроса — оба обменялись с провайдером"
        );
        assert_eq!(capture.lock().expect("capture lock").len(), 2, "на wire два запроса");
    }

    /// Гейт длины: оба ответа finish_reason=length → Err с диагностикой.
    /// Тихий обрезанный текст downstream не проходит (инвариант границы),
    /// ретрай ровно один — без зацикливания.
    #[test]
    fn cloud_length_twice_is_error_not_truncated_answer() {
        let (addr, server, capture) = serve_cloud_capture_seq(&[SSE_LENGTH_TRUNCATED, SSE_LENGTH_TRUNCATED]);
        let counter = Arc::new(AtomicU64::new(0));
        let engine = cloud_with_counter(&format!("http://{}", addr), counter.clone());
        let result = run_cloud(&engine);
        server.join().ok();

        let err = result.expect_err("дважды обрезанный ответ обязан быть ошибкой");
        assert!(
            err.contains("finish_reason=length"),
            "диагностика обязана называть причину: {err}"
        );
        assert_eq!(
            counter.load(Ordering::Relaxed),
            2,
            "ретрай ровно один, дальше — ошибка"
        );
        assert_eq!(capture.lock().expect("capture lock").len(), 2);
    }

    /// E2: адрес ПК-хоста нормализуется один раз — `/v1` не дублируется,
    /// хвостовые слэши и пробелы срезаются. Юзер вводит адрес как удобно
    /// (`http://192.168.1.10:8080`, `.../v1`, `.../v1/`), а URL вызова
    /// обязан быть один и тот же.
    #[test]
    fn remote_api_base_normalizes_v1_once() {
        assert_eq!(remote_api_base("http://192.168.1.10:8080"), "http://192.168.1.10:8080/v1");
        assert_eq!(remote_api_base("http://192.168.1.10:8080/"), "http://192.168.1.10:8080/v1");
        assert_eq!(remote_api_base("  http://host:8080  "), "http://host:8080/v1");
        assert_eq!(remote_api_base("http://host:8080/v1"), "http://host:8080/v1");
        assert_eq!(remote_api_base("http://host:8080/v1/"), "http://host:8080/v1");
        // `/v1` не должен склеиваться дважды даже при повторе вызова.
        assert_eq!(
            remote_api_base(&remote_api_base("http://host:8080")),
            "http://host:8080/v1"
        );
    }

    /// E2: движок ПК-хоста для остального кода — «внешний» (как облако):
    /// VRAM приложения не занимает, грамматику не поддерживает, локального
    /// пути модели у него нет. На этих фактах держатся гейты api/chat.rs
    /// и оркестратора (engine_permit, mmproj, параметры сэмплинга).
    #[test]
    fn remote_host_backend_is_external_and_grammarless() {
        let engine = LlmEngine::remote_host(
            "http://192.168.1.10:8080".to_string(),
            "qwen3-8b".to_string(),
            None,
            Arc::new(|_| {}),
        );
        assert!(engine.is_cloud());
        assert!(!engine.supports_grammar());
        assert!(!engine.is_multimodal());
        assert_eq!(engine.model_path(), "qwen3-8b");
        assert_eq!(engine.engine_mode(), "remote");
        assert_eq!(engine.engine_mode_detail(), "ПК-хост: http://192.168.1.10:8080");
        assert_eq!(engine.tok_per_sec(), 0.0);
        // ПК-хост не занимает память этого устройства — VRAM-гейт не его дело.
        assert!(!engine.suspend_for_external_compute());
        assert!(engine.resume_after_external_compute().is_ok());
    }
}
