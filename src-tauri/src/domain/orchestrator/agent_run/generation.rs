//! Генерация LLM в цикле агента: докачки по обрыву, ретраи переполнения/
//! таймаута/недоступности движка, состояние склейки кусков.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

/// Один шаг «докачного» цикла: генерация оборвалась по лимиту токенов → продолжаем
/// РОВНО с места обрыва (не регенерируем). При перерастании накопленных размышлений
/// сжимаем их отдельным малым LLM-вызовом в тезисы, чтобы не раздувать KV.
///
/// Возвращает `Ok(true)` если лимит продолжений исчерпан (вызывающий формирует ошибку),
/// `Ok(false)` — продолжай (вызывающий делает `continue` со следующей итерацией).
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_continuation_for_cutoff(
    log_cb: &dyn Fn(String),
    agent_id: &str,
    engine: &LlmEngine,
    model_params: &ModelParams,
    format_type: &str,
    cancel_flag: Arc<AtomicBool>,
    ctx_label: &str,
    stream_meta: Arc<Mutex<StreamMeta>>,
    raw_response: &str,
    is_answer_kind: bool,
    llm_messages: &mut Vec<LlmMessage>,
    continuation_raw: &mut String,
    continuation_mark: &mut Option<usize>,
    continuation_count: &mut usize,
) -> Result<bool, String> {
    *continuation_count += 1;
    if *continuation_count >= MAX_CONTINUATIONS {
        return Ok(true);
    }

    if continuation_mark.is_none() {
        *continuation_mark = Some(llm_messages.len());
    }
    // Накопливаем сырой текст — он нужен для финального вырезания ответа из размышлений.
    // Thinking-ветка клеит через '\n' (куски — независимые фрагменты думателя);
    // answer-ветка — ПРЯМОЙ склейкой: токены продолжения несут собственный ведущий
    // пробел (проба 13.04, 14.11.26: первый токен докачки — « жизни»), форсированный
    // '\n' ломал бы шов посреди предложения и попадал в опубликованный ответ.
    *continuation_raw = if continuation_raw.is_empty() {
        raw_response.to_string()
    } else if is_answer_kind {
        format!("{}{}", continuation_raw, raw_response)
    } else {
        format!("{}\n{}", continuation_raw, raw_response)
    };

    // ── Сжатие накопленных размышлений в тезисы (малый отдельный LLM-вызов) ──
    // ТОЛЬКО thinking-ветка (is_answer_kind=false): в answer-ветке continuation_raw —
    // это ОТВЕТ юзеру, а не мысли; компакт «в тезисы» стирал бы данные. acc_chars
    // учитывает ответ дважды (assistant-куски после mark + continuation_raw), piece1
    // ≤ 2048 ток ≈ 3-4.5к симв кириллицы → порог COMPACT_THRESHOLD_CHARS=6000
    // пробивался уже на докачке #2 (латентная потеря данных, ревизия плана 14.11.26).
    // Answer-ветка = чистый prefill без компакта (граница №3 ревью специалиста).
    if let (false, Some(mark)) = (is_answer_kind, *continuation_mark) {
        // Текущий оборванный кусок ещё НЕ запушен в llm_messages (пуш в конце
        // функции), поэтому учитываем и его — иначе компакт всегда запаздывает
        // на одну докачку и думатель успевает раздуться (потеря начала ответа,
        // раздутый KV-кэш).
        let acc_chars: usize = llm_messages[mark..]
            .iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.content.chars().count())
            .sum::<usize>()
            + continuation_raw.chars().count();
        if acc_chars > COMPACT_THRESHOLD_CHARS {
            let mut thinking = llm_messages[mark..]
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.content.clone())
                .collect::<Vec<_>>()
                .join("\n");
            if !continuation_raw.is_empty() {
                if !thinking.is_empty() {
                    thinking.push('\n');
                }
                thinking.push_str(continuation_raw);
            }
            log_cb(format!(
                "🧠 Размышления разрослись ({} символов) — сжатие в тезисы ({} токенов)...",
                thinking.chars().count(),
                COMPACT_MAX_TOKENS
            ));

            let saved_kind = stream_meta
                .lock()
                .map(|m| m.kind.clone())
                .unwrap_or_default();
            if let Ok(mut m) = stream_meta.lock() {
                m.kind = String::new(); // внутренняя генерация — не стримим в UI
            }
            let summary = engine.generate_chat(
                &[
                    LlmMessage {
                        role: "system".to_string(),
                        content: "Ты — инструмент сжатия внутренних размышлений агента. Сожми приложенные размышления до 10-14 коротких тезисов. Сохрани ВСЕ факты, термины, цифры и выводы. Пиши на языке исходного текста. Только тезисы, без вступлений.".to_string(),
                     ..Default::default()},
                    LlmMessage {
                        role: "user".to_string(),
                        content: thinking,
                     ..Default::default()},
                ],
                COMPACT_MAX_TOKENS,
                model_params,
                format_type,
                // Думатель запрещён: утилитарный вызов с потолком 300 ток.
                // Без флага Gemma4 тратила 296/300 на думатель и возвращала
                // 0 тезисов (лог 04.11.26 01:02), пустота затирала историю.
                true,
                cancel_flag.clone(),
                &format!("{}#compact", ctx_label),
                None,
                |_, _| {},
                log_cb,
            );
            if let Ok(mut m) = stream_meta.lock() {
                m.kind = saved_kind;
            }

            match summary {
                Ok(g) => {
                    let summary_text = tail_chars(&clean_thought_tags(&g.text), 2500);
                    // Пустой результат компакции НЕ затирает историю: truncate
                    // при пустом summary молча удалял накопленные размышления
                    // (кейс 04.11.26: 0 тезисов → пустой assistant в истории →
                    // модель объявила «технический сбой» и перезапустилась).
                    if summary_text.trim().is_empty() {
                        log_cb("⚠️ Сжатие вернуло пустой результат — продолжаю БЕЗ сжатия, история размышлений сохранена.".to_string());
                    } else {
                        llm_messages.truncate(mark);
                        llm_messages.push(LlmMessage {
                            role: "assistant".to_string(),
                            content: summary_text,
                            ..Default::default()
                        });
                        *continuation_mark = Some(llm_messages.len());
                        continuation_raw.clear();
                        log_cb("🧠 Размышления сжаты в тезисы, продолжаем с места обрыва.".to_string());
                    }
                }
                Err(e) => log_cb(format!(
                    "⚠️ Не удалось сжать размышления ({}), продолжаю без сжатия.",
                    e
                )),
            }
        }
    }

    // Prefill-продолжение (assistant-prefill, Anthropic-стиль): последним сообщением
    // остаётся assistant с сырым обрывком — chat-шаблон минимально закрывает тег
    // ассистента, и модель механически продолжает текст. Раньше сюда пушился ещё и
    // юзер-ход «продолжи ровно с места обрыва»: слабые модели (granite/Spark/LFM-
    // класс, прогоны 04.11.26) трактуют юзер-ход как НОВУЮ задачу и перезапускают
    // ответ с нуля с галлюцинациями. Рестарт устраняется формой запроса (§00.2),
    // а не наставлением; остаточный рестарт ловит детект
    // is_continuation_restart в run_agent_node.
    llm_messages.push(LlmMessage {
        role: "assistant".to_string(),
        content: raw_response.to_string(),
        ..Default::default()
    });
    log_cb(format!(
        "⏩ [{}] prefill-продолжение после обрыва (#{}, без юзер-хода)",
        agent_id, continuation_count
    ));
    Ok(false)
}

/// Докачка оборванного ВИДИМОГО ответа по лимиту токенов — SSOT-предикат условия входа.
/// MAX_TOKENS — механический факт «EOS не испущен»: модель не завершила ход, и никакая
/// эвристика по последнему символу («ответ кончился на . ! ?») не может это опровергнуть —
/// точка на месте обреза не означает «ответ закончен». Раньше пунктуационная эвристика
/// is_final_text входила в предикат и пропускала докачку для ответов, обрезанных на
/// финальной пунктуации (кейс synthesizer 14.11.26: msg_17 оборван на «...желание
/// „закрыться“.» — 543 ток. ответа из max_gen=2048, докачка не вызвана, обрывок
/// опубликован юзеру). Для ```json-конверта эвристику раньше отдельно прикрывал
/// envelope_truncated — теперь это покрывается строгой JSON-полнотой.
/// «Невалидный JSON» здесь — СТРОГАЯ полнота (parsers::is_complete_json_response):
/// рыхлая is_valid_json_action вытаскивает {...} из прозы, случайный объект в
/// середине обрезанного текста закрывал бы докачку (граница №1 ревью специалиста).
/// Сопряжённое правило: докачка этого типа идёт с выключенным думателем
/// (force_no_thinking в run_agent_node) — think к этому моменту уже завершён,
/// решение лежит в истории, повторная генерация мыслей жгла большую часть
/// бюджета каждой докачки (кейс excel_operator 03.11.26).
pub(crate) fn cutoff_continuation_conditions(stop_reason: &str, is_valid_json: bool) -> bool {
    stop_reason == "MAX_TOKENS" && !is_valid_json
}

pub(crate) fn has_json_thought_without_action(text: &str) -> bool {
    let json_str = if let Some(start) = text.find("```json") {
        let cs = start + 7;
        if let Some(end) = text[cs..].find("```") {
            Some(text[cs..cs + end].trim().to_string())
        } else {
            text[cs..].find('{').and_then(|brace_start| {
                text[cs + brace_start..].rfind('}').map(|brace_end| {
                    text[cs + brace_start..cs + brace_start + brace_end + 1]
                        .trim()
                        .to_string()
                })
            })
        }
    } else if text.contains('{') {
        text.find('{').and_then(|start| {
            text.rfind('}')
                .map(|end| text[start..=end].trim().to_string())
        })
    } else {
        None
    };

    if let Some(json) = json_str {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json)
            .or_else(|_| serde_json::from_str(&json.replace('\n', " ").replace('\r', "")))
        {
            let has_thought = val.get("thought").is_some();
            let has_target = val.get("target").is_some();
            let has_tool = val.get("tool").is_some();
            return has_thought && !has_target && !has_tool;
        }
        let has_thought_re = regex::Regex::new(r#""thought"\s*:"#)
            .ok()
            .map(|re| re.is_match(&json))
            .unwrap_or(false);
        let has_target_re = regex::Regex::new(r#""target"\s*:"#)
            .ok()
            .map(|re| re.is_match(&json))
            .unwrap_or(false);
        let has_tool_re = regex::Regex::new(r#""tool"\s*:"#)
            .ok()
            .map(|re| re.is_match(&json))
            .unwrap_or(false);
        return has_thought_re && !has_target_re && !has_tool_re;
    }
    false
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{

    /// Режим продолжения: парсим весь накопленный текст, а не последний кусок
    /// (JSON/ответ может быть разорван между итерациями докачки).
    /// Возвращает `(is_continuation, combined)`.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn continuation_state(&self, raw_response: &str) -> (bool, String) {
        let is_continuation = self.continuation_mark.is_some();
        // Склейка кусков по виду докачки: thinking-ветка — через '\n' (фрагменты
        // думателя), answer-ветка — прямой склейкой: токены продолжения несут
        // собственный ведущий пробел (проба 13.04, 14.11.26), форсированный '\n'
        // ломал бы шов посреди предложения опубликованного ответа.
        let combined = if is_continuation {
            if self.continuation_is_answer {
                format!("{}{}", self.continuation_raw, raw_response)
            } else {
                format!("{}\n{}", self.continuation_raw, raw_response)
            }
        } else {
            raw_response.to_string()
        };
        (is_continuation, combined)
    }

    /// Докачка оборванного видимого ответа по лимиту токенов (MAX_TOKENS при
    /// неполном JSON): думатель в этом вызове уже отработал, поэтому think
    /// выключается — все n_predict уходят в дописывание данных.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn handle_cutoff_continuation(
        &mut self,
        stop_reason: &str,
        parse_target: &str,
        raw_response: &str,
        force_no_thinking: &std::cell::Cell<bool>,
        ctx_label: &str,
    ) -> Result<Option<DispatchCtl>, String> {
        // Внедряем архитектурную проверку на обрыв (MAX_TOKENS): JSON-полнота —
        // СТРОГАЯ (is_complete_json_response). Рыхлая is_valid_json_action
        // вытаскивает {...} из прозы — случайный объект в середине обрезанного
        // ответа закрывал бы докачку (граница №1 ревью специалиста 14.11.26).
        let is_valid_json = parse_target.contains('{')
            && crate::domain::parsers::is_complete_json_response(parse_target);

        if cutoff_continuation_conditions(stop_reason, is_valid_json) {
            // Обрыв по лимиту: докачиваем с места обрыва вместо перегенерации.
            // Думатель в этом вызове УЖЕ отработал (обрыв — в видимом ответе;
            // обрыв в мыслях уходит в ветку выше, в докачку размышлений), решение
            // лежит в истории. Оставленный включённым think платил ~3/4 бюджета
            // КАЖДОЙ докачки за повторное обдумывание (кейс excel_operator
            // 03.11.26: think ~1495 ток + ответ ~545 ток из max_gen=2048, три
            // раза подряд — «не смог завершить ответ после 3 докачек»).
            // Отключаем: все n_predict уходят в дописывание данных. Механика —
            // та же, что у «думателя без ответа» выше; флаг живёт до конца
            // прогона агента.
            force_no_thinking.set(true);
            self.continuation_is_answer = true;
            if push_continuation_for_cutoff(
                &self.log_cb,
                &self.agent.id,
                self.engine,
                self.model_params,
                self.format_type,
                self.cancel_flag.clone(),
                ctx_label,
                self.stream_meta.clone(),
                raw_response,
                true,
                &mut self.llm_messages,
                &mut self.continuation_raw,
                &mut self.continuation_mark,
                &mut self.continuation_count,
            )? {
                self.final_response = format!("{} Агент '{}' не смог завершить ответ после {} докачек (модель упирается в лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id, MAX_CONTINUATIONS);
                return Ok(Some(DispatchCtl::Break));
            }
            return Ok(Some(DispatchCtl::Continue));
        }
        Ok(None)
    }
}
