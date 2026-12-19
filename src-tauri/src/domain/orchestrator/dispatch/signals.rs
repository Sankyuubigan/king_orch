//! Сигнальный контур диспетчеризации: тексты guard-ретрая за недоставленный
//! сигнал (`signal_retry_texts`), детерминированная fallback-экстракция
//! (`RunContext::try_fallback_signal`) и обработка `emit_signal`
//! (`RunContext::handle_emit_signal`).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::*;
use crate::domain::parsers::*; // strip_tool_call, extract_think_content
use crate::domain::signals::{
    build_cloud_signal_prompt_block, extract_signal_value_from_text, is_slot_verdict_contract,
    normalize_signal_value, validate_signal_value, SignalContract,
};
use serde_json::Value;

/// Тексты guard-ретрая за недоставленный обязательный сигнал: маркер в цепочку
/// действий (юзеру) + подсказка модели (llm_messages). Чистая функция —
/// тестируется без движка.
///
/// Слотовый контракт (Вариант B): подсказка — SSOT-блок
/// [`build_cloud_signal_prompt_block`] (те же якоря, что в попытке 1), БЕЗ
/// требования emit_signal — промпт попытки 1 сам говорит «emit_signal вызывать
/// НЕ нужно», противоречивый фидбек устранён (инцидент 09.11.2026: dots по
/// слотовому промпту писала прозу, guard же требовал конверт). Конвертный
/// контракт — прежние тексты дословно.
pub(super) fn signal_retry_texts(contract: &SignalContract, attempt: usize) -> (String, String) {
    if is_slot_verdict_contract(&contract.value_schema) {
        let marker = format!(
            "⚠️ СИГНАЛ НЕ СОБРАН (попытка {}): в ответе нет машиночитаемых слотовых вердиктов контракта \"{}\" — вердикт не получен. Ответ возвращён модели на доработку.",
            attempt, contract.key
        );
        let hint = format!(
            "⚠️ Твой предыдущий ответ (выше) не содержал машиночитаемых слотовых вердиктов — сигнал из него собрать не удалось, это ОШИБКА. Повтори ответ строго по формату ниже; после КАЖДОЙ строки-якоря обязана идти пара \"имя_поля\": <вердикт>.\n{}",
            build_cloud_signal_prompt_block(contract)
        );
        (marker, hint)
    } else {
        (
            format!(
                "⚠️ СИГНАЛ НЕ ДОСТАВЛЕН (попытка {}): ответ модели не содержал обязательного вызова emit_signal (\"{}\") — вердикт не получен. Ответ возвращён модели на доработку.",
                attempt, contract.key
            ),
            format!(
                "⚠️ Твой предыдущий ответ (выше) НЕ содержал обязательного вызова инструмента emit_signal с ключом \"{}\" — результат не доставлен, это ОШИБКА. Прозаический вердикт вместо вызова инструмента не принимается. Выдай ВЕСЬ результат ТОЛЬКО вызовом emit_signal: {{\"tool\": \"emit_signal\", \"arguments\": {{\"key\": \"{}\", \"value\": <результат по контракту>}}}}.",
                contract.key, contract.key
            ),
        )
    }
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Детерминированная fallback-экстракция сигнала из текста (БЕЗ LLM-вызова):
    /// агент должен звать emit_signal нативно, но если он этого не сделал, а
    /// контракт есть — экстракция по допустимым значениям контракта (ключ-
    /// привязка + required-гейт, signals.rs — мусор не изготавливается). Успех:
    /// pending_signal (единый канал доставки в signal bus + messages[]) +
    /// signal_saved = true. Возвращает true, если сигнал извлечён.
    pub(crate) fn try_fallback_signal(&mut self, contract: &SignalContract, candidate: &str) -> bool {
        let user_text: String = self
            .messages
            .iter()
            .filter(|m| m.msg_type == "message" && m.author.as_deref() == Some("user"))
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let extract_input = format!("{}\n{}", user_text, candidate);
        let Some(value) = extract_signal_value_from_text(contract, &extract_input) else {
            return false;
        };
        // Единая точка нормализации+валидации (ТЗ спеца, Задача 2): fallback
        // НЕ обходит SSOT-валидатор — битую форму не сохраняем, работает
        // штатный GUARD-ретрай. Сохраняется нормализованное значение.
        let normalized = normalize_signal_value(&contract.value_schema, &value);
        if let Err(e) = validate_signal_value(contract, &normalized) {
            (self.log_cb)(format!(
                "📡 Fallback-экстракция '{}' отклонена валидатором: {}",
                contract.key, e
            ));
            return false;
        }
        let value = normalized;
        // Сигнал сохраняется КАК ИЗВЛЕЧЕН: агент-специфичной механики в движке
        // нет — доменные вычисления (напр. раскладка вектора на этажи кейса)
        // делают ноды custom_tool_call графа команды.
        let mut map = serde_json::Map::new();
        map.insert(contract.key.clone(), value.clone());
        let signal_msg = ChatMessage {
            id: Some(format!("msg_{}", *self.msg_counter)),
            msg_type: "signal".to_string(),
            content: serde_json::Value::Object(map).to_string(),
            sub_calls: None,
            author: Some(self.agent.id.clone()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: Some(2),
            author_name: Some(self.agent.name.clone()),
        };
        // Сигнал отдаём через pending_signal — единый канал доставки в
        // signal bus + messages[] (nodes.rs:518 для воркера, dispatch.rs:887
        // для сабагента). Прямой push в messages оставлял сигнал невидимым
        // для SignalRouter/ConditionRouter (баг «тихий обрыв графа»).
        *self.msg_counter += 1;
        self.pending_signal = Some(signal_msg);
        self.signal_saved = true;
        (self.log_cb)(format!(
            "📡 Сигнал '{}' извлечён из текста ответа (fallback): {}",
            contract.key, value
        ));
        true
    }

    /// Обработка emit_signal — вынесена из execute_tool_call для переиспользования
    /// в Phase 2 (JSON-only fallback). Возвращает Break (сигнал сохранён) или
    /// Continue (ошибка — модель должна исправить конверт).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_emit_signal(
        &mut self,
        arguments: &Value,
        thought: &str,
        gen_start: Instant,
        raw_response: &str,
        combined: &str,
        parse_target: &str,
        _response: &str,
        json_only_rescue: bool,
        is_continuation: bool,
    ) -> Result<DispatchCtl, String> {
        let mut key_val = arguments.get("key");
        let mut val_val = arguments.get("value");
        if key_val.is_none() && val_val.is_none() {
            if let Some(props) = arguments.get("properties") {
                key_val = props.get("key");
                val_val = props.get("value");
            }
        }
        let key = key_val.and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        let value = val_val.filter(|v| !v.is_null());

        if let (Some(key), Some(value)) = (key, value) {
            // Нормализация вердикт-union полей (06.11.2026, инцидент
            // маршрутизации): строка «false (пояснение)» — склеенная форма
            // отказа вместо литерала `false`; канонизируется ДО валидации
            // и сохранения. Единая точка всех путей сигнала (слоты, конверт,
            // облако): в messages[] форма `string|false` однозначна (§00.2).
            let normalized = self
                .signal_contract
                .as_ref()
                .map(|c| normalize_signal_value(&c.value_schema, value))
                .unwrap_or_else(|| value.clone());
            let value = &normalized;
            // ЧЕСТНАЯ валидация формы сигнала против контракта (SSOT).
            if let Some(contract) = &self.signal_contract {
                // Проверка ключа (ТЗ спеца, Задача 2): чужой key — ошибка
                // тула тем же путём, что валидационная (кап + фидбек с
                // правильным contract.key).
                let validation_result = if key != contract.key {
                    Err(format!(
                        "Ошибка: emit_signal вызван с ключом '{}', но контракт агента требует ключ '{}'. Исправь и вызови СНОВА.",
                        key, contract.key
                    ))
                } else {
                    validate_signal_value(contract, value)
                };
                if let Err(e) = validation_result {
                    self.consecutive_failed_tools += 1;
                    (self.log_cb)(format!("⚠️ emit_signal: '{}' валидация: {}", key, e));
                    if self.consecutive_failed_tools >= 3 {
                        // §00.2: бесконечный цикл перегенераций структурно
                        // исключён — жёсткий кап, как у обычных тулов (3
                        // неудачи подряд → честный стоп). Инцидент 03.11.2026:
                        // ветка инкрементировала счётчик, но нигде не
                        // проверяла — валидатор молотил 16+ попыток по ~26 с.
                        self.final_response = format!(
                            "{} Лимит неудачных попыток сигнала ({}). Агент: '{}'. Сигнал: '{}'. Невозможно продолжить.",
                            AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id, key
                        );
                        return Ok(DispatchCtl::Break);
                    }
                    // Ошибка обязана дойти до эмиттера: без фидбека ретрай
                    // слепой (модель не видит причину и перегенерирует то же
                    // самое — вторая половина инцидента 03.11.2026).
                    self.tool_calls.push(ToolCallInfo {
                        tool_name: "emit_signal".to_string(),
                        arguments: arguments.to_string(),
                        result: e.clone(),
                    });
                    self.llm_messages.push(LlmMessage {
                        role: "assistant".to_string(),
                        content: if is_continuation {
                            combined.to_string()
                        } else {
                            raw_response.to_string()
                        },
                        ..Default::default()
                    });
                    self.continuation_raw.clear();
                    self.continuation_mark = None;
                    // Слот-осведомлённый фидбек (ТЗ спеца, Задача 2): слотовый
                    // контракт emit_signal не вызывает — противоречие с его
                    // системным промптом устранено.
                    let feedback = if is_slot_verdict_contract(&contract.value_schema) {
                        "⚠️ Сигнал не сохранён. Исправь указанную ошибку и повтори ответ в строгом слотовом формате (инструмент emit_signal вызывать НЕ нужно).".to_string()
                    } else {
                        "⚠️ Сигнал не сохранён. Исправь value и вызови emit_signal СНОВА со всеми обязательными полями контракта.".to_string()
                    };
                    self.llm_messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: format!(
                            "[РЕЗУЛЬТАТ ИНСТРУМЕНТА emit_signal]:\n{}\n\n{}",
                            e, feedback
                        ),
                        ..Default::default()
                    });
                    return Ok(DispatchCtl::Continue);
                }
            }
            self.consecutive_failed_tools = 0;
            self.signal_saved = true;
            // Сигнал сохраняется КАК ВЫДАН: никакой агент-специфичной механики в
            // общем emit-пути нет (движок агент-агностичен). Доменные вычисления
            // над сигналом (напр. раскладка вектора на этажи кейса) — ноды
            // custom_tool_call в графе команды (compute_pattern → compute_pattern_type).
            let signal_content = serde_json::json!({key: normalized}).to_string();
            let signal_msg = ChatMessage {
                id: Some(format!("msg_{}", self.msg_counter)),
                msg_type: "signal".to_string(),
                content: signal_content.clone(),
                sub_calls: None,
                author: Some(self.agent.id.clone()),
                model: None,
                time_sec: None,
                attachments: None,
                phase: Some(2),
                author_name: Some(self.agent.name.clone()),
            };
            self.pending_signal = Some(signal_msg);
            *self.msg_counter += 1;
            (self.log_cb)(format!(
                "📡 emit_signal: '{}' = {} (в messages[], signal bus подхватит после узла)",
                key,
                safe_truncate(&signal_content, 200)
            ));

            // Результат (анализ) агента в messages[] сохраняет вызывающий.
            let (analysis, _) = strip_tool_call(parse_target);
            let analysis = if analysis.trim().is_empty() {
                let think_contents = extract_think_content(raw_response);
                if !think_contents.is_empty() {
                    think_contents.join("\n\n")
                } else if thought.is_empty() {
                    // Конверт сигнала больше не несёт поле thought (двухфазный режим:
                    // размышления агента уже сохранены как отдельное thought-сообщение
                    // в Phase 1). Не подставляем сюда сырой JSON-конверт — иначе он
                    // попадёт в сообщение агента в GUI.
                    String::new()
                } else {
                    thought.to_string()
                }
            } else {
                analysis
            };

            // Слот отчёта обязан существовать (draft_count_for_contract ≥ 1),
            // поэтому пустой анализ при валидном сигнале в ОСНОВНОМ вызове —
            // аномалия: модель выдала пустой черновик либо путь извлечения сломан.
            // Phase-2 JSON-only rescue исключён: там отчёт не нужен (мысли
            // Phase 1 уже сохранены отдельным thought-сообщением). Диагностика,
            // не маскировка: сигнал сохраняется как обычно.
            if analysis.trim().is_empty() && !json_only_rescue {
                log::warn!(
                    "emit_signal: пустой отчёт при валидном сигнале '{}' (агент '{}', depth={})",
                    key,
                    self.agent.id,
                    self.depth
                );
            }
            (self.log_cb)(format!(
                "💭 Мысль {} [d={}] (сигнал + анализ) [⏱{:.1}с]: {}",
                self.agent.name,
                self.depth,
                gen_start.elapsed().as_secs_f32(),
                safe_truncate(&analysis, 500)
            ));
            self.tool_calls.push(ToolCallInfo {
                tool_name: "emit_signal".to_string(),
                arguments: arguments.to_string(),
                result: format!("✅ Сигнал '{}' сохранён", key),
            });
            self.final_response = if self.signal_analysis.is_empty() {
                analysis
            } else {
                self.signal_analysis.clone()
            };
            return Ok(DispatchCtl::Break);
        } else {
            let key_str = arguments
                .get("key")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "отсутствует".to_string());
            let val_str = arguments
                .get("value")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "отсутствует".to_string());
            (self.log_cb)(format!("❌ emit_signal: невалидный конверт (key={}, value={}). Требуется {{\"key\":\"...\",\"value\":...}}", key_str, val_str));
            self.consecutive_failed_tools += 1;
            // Симметричный кап (ТЗ спеца, Задача 2): ветка невалидного
            // конверта раньше инкрементировала счётчик без проверки —
            // бесконечный цикл перегенераций.
            if self.consecutive_failed_tools >= 3 {
                self.final_response = format!(
                    "{} Лимит неудачных попыток сигнала ({}). Агент: '{}'. Невозможно продолжить.",
                    AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id
                );
                return Ok(DispatchCtl::Break);
            }
            self.tool_calls.push(ToolCallInfo {
                tool_name: "emit_signal".to_string(),
                arguments: arguments.to_string(),
                result: format!("❌ Невалидный конверт: key={}, value={}", key_str, val_str),
            });
            self.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if combined.is_empty() {
                    raw_response.to_string()
                } else {
                    combined.to_string()
                },
                ..Default::default()
            });
            self.continuation_raw.clear();
            self.continuation_mark = None;
            self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!(
                "Ошибка: emit_signal требует 'key' (строка) и 'value' (объект). Получено: key={}, value={}. Исправь и вызови СНОВА.",
                key_str, val_str
            ) , ..Default::default()});
            return Ok(DispatchCtl::Continue);
        }
    }
}

#[cfg(test)]
mod signal_retry_tests {
    use super::*;

    /// Слотовый контракт: guard-подсказка — тот же SSOT-слотовый блок, что в
    /// попытке 1, и НЕ требует emit_signal (промпт попытки 1 сам говорит
    /// «вызывать НЕ нужно» — противоречие guard↔промпт устранено, 09.11.2026).
    #[test]
    fn signal_retry_texts_slot_mode_matches_prompt_and_never_demands_emit_signal() {
        let contract = SignalContract {
            key: "validator_report".to_string(),
            value_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "e1": { "anyOf": [{ "type": "string", "minLength": 1, "maxLength": 200 }, { "const": false }] },
                    "target": { "type": "string", "minLength": 1, "maxLength": 160 }
                },
                "required": ["e1", "target"]
            }),
        };
        let (marker, hint) = signal_retry_texts(&contract, 1);
        assert!(marker.contains("СИГНАЛ НЕ СОБРАН"), "{marker}");
        assert!(marker.contains("validator_report"), "{marker}");
        assert!(
            !marker.contains("emit_signal"),
            "слотовый маркер не должен звать emit_signal: {marker}"
        );
        assert!(hint.contains("Element 1: "), "подсказка обязана нести слотовый SSOT-блок: {hint}");
        assert!(hint.contains("Target: "), "финальные слоты тоже в блоке: {hint}");
        assert!(
            hint.contains("вызывать НЕ нужно"),
            "подсказка обязана совпадать с промптом попытки 1: {hint}"
        );
    }

    /// Конвертный контракт: прежние тексты дословно (регрессия формулировок
    /// запрещена — юзер и модель привыкали к «СИГНАЛ НЕ ДОСТАВЛЕН»).
    #[test]
    fn signal_retry_texts_envelope_mode_preserves_legacy_wording() {
        let contract = SignalContract {
            key: "focus_keeper".to_string(),
            value_schema: serde_json::json!({ "type": "string", "enum": ["Конкретная проблема", "Кластер"] }),
        };
        let (marker, hint) = signal_retry_texts(&contract, 2);
        assert_eq!(
            marker,
            "⚠️ СИГНАЛ НЕ ДОСТАВЛЕН (попытка 2): ответ модели не содержал обязательного вызова emit_signal (\"focus_keeper\") — вердикт не получен. Ответ возвращён модели на доработку."
        );
        assert!(
            hint.contains("Выдай ВЕСЬ результат ТОЛЬКО вызовом emit_signal"),
            "{hint}"
        );
        assert!(
            hint.contains("{\"tool\": \"emit_signal\", \"arguments\": {\"key\": \"focus_keeper\""),
            "{hint}"
        );
    }
}
