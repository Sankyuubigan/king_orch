//! 🧩 Психотерапевт 2.0 — нативные тулы детерминированного состояния кейса
//! (ТЗ спеца, 28.12.2026; SSOT-replay 28.12.2026).
//!
//! Архитектурная разница с версией 1.0: карточка кейса — НЕ сигнал модели, а
//! детерминированное состояние, которое считает только код. Единственный
//! источник правды — сам JSON чата: signal-сообщения `analyst_patch` и
//! `verifier_verdicts` прошлых ходов. Файла состояния на диске нет:
//! `load_state` — чистый replay пар (патч → вердикты → шаг), `commit_state`
//! считает текущий ход той же функцией шага `apply_turn_step` (один SSOT
//! логики, без дублирования). Модель (аналитик/верификатор) отдаёт ТОЛЬКО
//! дельта-патчи и вердикты по заявкам.
//!
//! Фаерволы (ТЗ, «кто что видит»):
//! - `confirmed_summary` (для верификатора): только мишень, класс e6 и
//!   подтверждённые e1..e9 — БЕЗ гипотез и имён векторов;
//! - `claims_text` (для верификатора): только строки заявок — БЕЗ гипотез;
//! - `verifier` не видит гипотез вообще, а заявки подтверждаются только через
//!   его вердикты (шаг без вердиктов не применяет claims).
//!
//! SSOT переиспользуется из [`super::psycho`]: каталог векторов
//! ([`PATTERN_VECTORS`]), защитные предпосылки ([`DEFENSE_PREREQS`]), формат
//! case_report и канон ключей e1..e9 — копий нет.

use std::collections::BTreeMap;
use std::path::Path;

use crate::infra::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::psycho::{
    cap_first, parse_input_object, pattern_vector, pattern_vector_e3, resolve_agents_file,
    read_section, DEFENSE_PREREQS, E_KEYS,
};

/// Допустимые ходы аналитика (enum схемы `analyst_patch`).
const MOVE_TYPES: [&str; 6] = [
    "clarify_e6",
    "probe_element",
    "split_hypotheses",
    "immerse_e9",
    "deepen_e3",
    "ready_to_heal",
];

// ───────────────────────────── состояние кейса ─────────────────────────────

/// Подтверждённый элемент e1..e9: формулировка пользователя ( словами
/// пользователя, собранными верификатором) + ход подтверждения.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ConfirmedItem {
    pub text: String,
    pub turn: u32,
}

/// Гипотеза-вектор каталога с доказательствами за/против.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HypothesisItem {
    pub vector_id: String,
    /// "active" | "ruled_out"
    pub status: String,
    pub evidence_for: String,
    pub evidence_against: String,
}

/// Карточка кейса 2.0 — вычисляемое состояние (SSOT — signal-сообщения чата,
/// replay). Пишет только код.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CaseStateV2 {
    pub turn: u32,
    pub target: String,
    /// "none" | "somatic_only" | "life_event"
    pub e6_state: String,
    pub confirmed: BTreeMap<String, ConfirmedItem>,
    pub hypotheses: Vec<HypothesisItem>,
    /// Append-only (ТЗ: модель не перезаписывает; дедуп без регистра).
    pub tried_angles: Vec<String>,
    pub immersion_done: bool,
}

impl Default for CaseStateV2 {
    fn default() -> Self {
        Self {
            turn: 0,
            target: String::new(),
            e6_state: "none".to_string(),
            confirmed: BTreeMap::new(),
            hypotheses: Vec::new(),
            tried_angles: Vec::new(),
            immersion_done: false,
        }
    }
}

impl CaseStateV2 {
    /// Состояние есть = подтверждён e6 И его класс "life_event".
    fn has_situation(&self) -> bool {
        self.e6_state == "life_event" && self.confirmed.contains_key("e6")
    }

    /// Защитный слой закрыт = ситуация есть И все предпосылки защиты (без e6)
    /// подтверждены.
    fn core_ready(&self) -> bool {
        self.has_situation()
            && DEFENSE_PREREQS.iter().all(|e| self.confirmed.contains_key(*e))
    }

    /// Недостающие элементы защиты (без e6 — ситуация уже отсечена гейтом
    /// `has_situation`).
    fn missing_defense_elements(&self) -> Vec<&'static str> {
        DEFENSE_PREREQS
            .iter()
            .copied()
            .filter(|e| !self.confirmed.contains_key(*e))
            .collect()
    }

    fn active_hypotheses(&self) -> Vec<&HypothesisItem> {
        self.hypotheses
            .iter()
            .filter(|h| h.status == "active")
            .collect()
    }

    /// Все гейты принятия вектора закрыты и активна ровно одна гипотеза
    /// (добавка к букве ТЗ из разведки: непустая мишень — иначе
    /// `save_neurosis_case` упадёт на уже «найденном» паттерне; §00.2).
    fn pattern_found(&self) -> bool {
        self.has_situation()
            && self.core_ready()
            && self.confirmed.contains_key("e3")
            && self.active_hypotheses().len() == 1
            && !self.target.trim().is_empty()
    }

    /// Стадия по состоянию (та же функция в `load_state` и `commit_state` —
    /// SSOT стадии). Может расходиться с `effective_move` хода — оба в output.
    fn stage(&self) -> &'static str {
        if !self.has_situation() {
            return "gather_e6";
        }
        if !self.core_ready() {
            return "gather_defense";
        }
        if self.pattern_found() {
            return "ready_to_heal";
        }
        let active = self.active_hypotheses().len();
        if active >= 2 {
            return "split_hypotheses";
        }
        if !self.immersion_done && active == 1 {
            return "immerse_e9";
        }
        // 0 активных (продолжаем разведку) либо сцена уже была, e3 ещё не вскрыт.
        "deepen_e3"
    }
}

// ───────────────────────────── разбор аргументов ─────────────────────────────

/// Значение аргумента ноды: строки-литералы шаблонов движок НЕ резолвит при
/// отсутствии источника (`{{ signals.x }}` остаётся текстом) — такой литерал
/// честно трактуется как ОТСУТСТВИЕ значения, а не как мусор.
fn optional_json(raw: &str, hint: &str) -> Result<Option<Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || (trimmed.starts_with("{{") && trimmed.ends_with("}}")) {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("{hint} — не валидный JSON: {e}"))?;
    Ok(Some(parsed))
}

/// Аргумент-объект: строка JSON (как движок сериализует не-строку) или сам
/// объект в тестах; литерал шаблона/пусто — честный Err (обязательный вход).
fn required_object(raw: &str, hint: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("{{") && trimmed.ends_with("}}") {
        return Err(format!(
            "{hint} не подставился (шаблон остался литералом) — источник сигнала/ноды недоступен"
        ));
    }
    match serde_json::from_str(trimmed) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(other) => Err(format!(
            "{hint} обязан быть JSON-объектом, получено: {}",
            super::psycho::json_repr(&other)
        )),
        Err(e) => Err(format!("{hint} — не валидный JSON: {e}")),
    }
}

fn string_field(obj: &Value, key: &str) -> String {
    obj.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

// ───────────────────────────── summaries (фаерволы) ─────────────────────────────

/// Формулировка подтверждённого элемента с ходом подтверждения.
fn confirmed_line(key: &str, item: &ConfirmedItem) -> String {
    format!("- {key} (ход {}): {}", item.turn, item.text)
}

/// Сводка подтверждённого для ВЕРИФИКАТОРА — фаервол: только мишень, класс e6
/// и подтверждённые e1..e9. Гипотез и векторов здесь быть не может.
fn confirmed_summary(state: &CaseStateV2) -> String {
    let mut lines = vec![
        format!("Мишень: {}", target_display(state)),
        format!("Класс e6: {}", state.e6_state),
    ];
    if state.confirmed.is_empty() {
        lines.push("Подтверждённые элементы: пока нет.".to_string());
    } else {
        lines.push("Подтверждённые элементы (словами пользователя):".to_string());
        for key in E_KEYS {
            if let Some(item) = state.confirmed.get(key) {
                lines.push(confirmed_line(key, item));
            }
        }
    }
    lines.join("\n")
}

fn target_display(state: &CaseStateV2) -> String {
    if state.target.trim().is_empty() {
        "(пока не определена)".to_string()
    } else {
        state.target.clone()
    }
}

/// Полная карточка для АНАЛИТИКА: мишень, подтверждённое, гипотезы с
/// доказательствами, пробованные углы (последние 20), флаг погружения.
fn state_summary(state: &CaseStateV2) -> String {
    let mut lines = vec![
        format!("Мишень: {}", target_display(state)),
        format!("Класс e6: {}", state.e6_state),
    ];
    if state.confirmed.is_empty() {
        lines.push("Подтверждённые элементы: пока нет.".to_string());
    } else {
        lines.push("Подтверждённые элементы (словами пользователя):".to_string());
        for key in E_KEYS {
            if let Some(item) = state.confirmed.get(key) {
                lines.push(confirmed_line(key, item));
            }
        }
    }
    if state.hypotheses.is_empty() {
        lines.push("Гипотезы: пока нет — выдвинь 2–3 по каталогу векторов.".to_string());
    } else {
        lines.push("Гипотезы (векторы каталога, с доказательствами):".to_string());
        for h in &state.hypotheses {
            lines.push(format!(
                "- [{}] {}: за: {}; против: {}",
                h.status, h.vector_id, h.evidence_for, h.evidence_against
            ));
        }
    }
    if state.tried_angles.is_empty() {
        lines.push("Пробованные углы сцен: пока нет.".to_string());
    } else {
        let recent: Vec<&str> = state
            .tried_angles
            .iter()
            .rev()
            .take(20)
            .rev()
            .map(String::as_str)
            .collect();
        lines.push(format!("Пробованные углы сцен (последние {}): {}", recent.len(), recent.join(", ")));
    }
    lines.push(format!(
        "Первое погружение в сцену e9 уже показано: {}",
        if state.immersion_done { "да" } else { "нет" }
    ));
    lines.join("\n")
}

/// Компактный контекст для СПИКЕРА: мишень, подтверждённые факты, углы сцен
/// (не повторять), флаг погружения; при разводке гипотез — суть развилки из
/// доказательств (БЕЗ имён векторов и номеров типов).
fn speaker_context(state: &CaseStateV2, effective_move: &str) -> String {
    let mut lines = vec![format!("Мишень: {}", target_display(state))];
    if state.confirmed.is_empty() {
        lines.push("Подтверждённые факты кейса: пока нет.".to_string());
    } else {
        let facts: Vec<String> = E_KEYS
            .iter()
            .filter_map(|key| state.confirmed.get(*key).map(|item| format!("{key}: {}", item.text)))
            .collect();
        lines.push(format!("Подтверждённые факты кейса: {}", facts.join("; ")));
    }
    if state.tried_angles.is_empty() {
        lines.push("Уже показанные сцены/углы: пока нет.".to_string());
    } else {
        let recent: Vec<&str> = state
            .tried_angles
            .iter()
            .rev()
            .take(20)
            .rev()
            .map(String::as_str)
            .collect();
        lines.push(format!("Уже показанные сцены/углы (не повторять): {}", recent.join(", ")));
    }
    lines.push(format!(
        "Погружение в сцену e9 уже было: {}",
        if state.immersion_done { "да" } else { "нет" }
    ));
    if effective_move == "split_hypotheses" {
        let active = state.active_hypotheses();
        let mut fork: Vec<String> = Vec::new();
        for h in active.iter().take(2) {
            // Суть гипотезы для пользователя: доказательства за, фолбэк —
            // житейская суть боли e3 каталога. Векторы/номера НЕ показываем.
            let essence = {
                let trimmed = h.evidence_for.trim();
                if trimmed.is_empty() {
                    pattern_vector_e3(&h.vector_id).unwrap_or_default().to_string()
                } else {
                    trimmed.to_string()
                }
            };
            if !essence.is_empty() {
                fork.push(essence);
            }
        }
        if fork.len() == 2 {
            lines.push(format!(
                "Скрытая суть ведущей гипотезы для проверки в живой сцене (без вариантов на выбор): {}; альтернативная грань для сверки по реакции: {}",
                fork[0], fork[1]
            ));
        }
    }
    lines.join("\n")
}

// ───────────────────────────── psycho_v2_ngm_side ─────────────────────────────

/// Правило сторон тела по биологической рукости (SSOT формулировок —
/// `psychotherapist/database/ngm_sides_of_body.md`): соматик-переводчику
/// нужна одна строка, которую он обязан использовать дословно.
pub fn ngm_side(args_json: &str) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полем handedness")?;
    let handedness = parsed
        .get("handedness")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let polarity_rule = match handedness {
        "right" => "Биологический правша: правая сторона тела (ведущая) = Сторона Партнёра, \
                    левая сторона тела = Сторона «Мать / Дитя».",
        "left" => "Биологический левша: левая сторона тела (ведущая) = Сторона Партнёра, \
                   правая сторона тела = Сторона «Мать / Дитя».",
        "unknown" => "Биологическая рукость не определена: правило сторон не применяется — \
                      не назначай категорию «Мать / Дитя» или «Партнёр» по стороне тела.",
        other => {
            return Err(format!(
                "handedness \"{other}\" вне списка right|left|unknown"
            ))
        }
    };
    Ok(json!({ "polarity_rule": polarity_rule }))
}

// ───────────────────────────── psycho_v2_load_state ─────────────────────────────

/// Перенос импортированного кейса в свежее состояние: мишень + непустые
/// e1..e9 (строками) → confirmed с ходом 0; e6 непуст → класс "life_event".
fn apply_imported_case(state: &mut CaseStateV2, imported_cases: &Value) -> Result<(), String> {
    let Value::Array(cases) = imported_cases else {
        return Ok(()); // пустой/не-массив — не ошибка, импорта просто нет
    };
    let Some(first) = cases.first() else {
        return Ok(());
    };
    let Value::Object(entry) = first else {
        return Ok(());
    };
    // Формат import_neurosis_case: {file_name, origin, case}; фолбэк — сам
    // объект является кейсом (плоский формат).
    let case = match entry.get("case").filter(|c| c.is_object()) {
        Some(c) => c,
        None => first,
    };
    let target = case
        .get("target")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !target.is_empty() {
        state.target = cap_first(target);
    }
    for key in E_KEYS {
        let text = case
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if !text.is_empty() {
            state.confirmed.insert(
                key.to_string(),
                ConfirmedItem {
                    text: cap_first(text),
                    turn: 0,
                },
            );
        }
    }
    if state.confirmed.contains_key("e6") {
        state.e6_state = "life_event".to_string();
    }
    Ok(())
}

// ───────────────────────── шаг кейса (SSOT: replay + commit) ─────────────────────────

/// Итог одного шага кейса (`apply_turn_step`): производные от состояния
/// значения, которые нужны и replay'ю (валидация гейтов прошлого хода), и
/// ответу `commit_state`.
struct StepOutcome {
    pattern_found: bool,
    stage: &'static str,
    effective_move: String,
    gate_note: String,
    move_focus: String,
}

/// ЕДИНСТВЕННАЯ функция шага кейса (SSOT логики): применяет дельта-патч
/// аналитика (+ вердикты верификатора, если на ходе была верификация) к
/// состоянию. Её используют и `load_state` (replay прошлых ходов из чата),
/// и `commit_state` (текущий ход) — логика гейтов не дублируется:
///
/// turn += 1 → target_update → вердикты (claims применяются ТОЛЬКО через них)
/// → гипотезы → add_angle → гейты/effective_move.
fn apply_turn_step(
    state: &mut CaseStateV2,
    patch: &Value,
    verdicts: Option<&Value>,
) -> Result<StepOutcome, String> {
    // 1) Ход вперёд.
    state.turn += 1;

    // 2) Мишень: только если аналитик явно обновил непустой строкой.
    let target_update = string_field(patch, "target_update");
    if !target_update.trim().is_empty() {
        state.target = cap_first(target_update.trim());
    }

    // 3) Вердикты верификатора: без них заявки НЕ применяются (фаервол —
    // аналитик не может подтвердить сам себя).
    if let Some(verdicts) = verdicts {
        apply_verdicts(state, verdicts)?;
    }

    // 4) Гипотезы и 5) тег сцены.
    apply_hypotheses_updates(state, patch)?;
    apply_add_angle(state, patch)?;

    // 6) Гейты и эффективный ход. move_type вне enum — честный Err (контракт
    // сигнала гарантирует enum; мусор означает обход контракта).
    let patch_move = string_field(patch, "move_type");
    if !MOVE_TYPES.contains(&patch_move.as_str()) {
        return Err(format!(
            "patch.move_type \"{patch_move}\" вне списка {}",
            MOVE_TYPES.join("|")
        ));
    }
    let has_situation = state.has_situation();
    let core_ready = state.core_ready();
    let active_count = state.active_hypotheses().len();
    let pattern_found = state.pattern_found();

    let (effective_move, gate_note) = if pattern_found {
        ("ready_to_heal".to_string(), String::new())
    } else if !has_situation {
        (
            "clarify_e6".to_string(),
            String::new(), // гейт очевиден аналитику и без пояснения
        )
    } else if !core_ready {
        (
            "probe_element".to_string(),
            String::new(),
        )
    } else if patch_move == "ready_to_heal" {
        // Гейты ещё не закрыты, а аналитик уже готов лечить — это НЕ провал,
        // а уточняющий шаг: пользователь видит продолжение диагностики.
        if active_count >= 2 {
            (
                "split_hypotheses".to_string(),
                "Готовность к лечению пока не подтверждена: конкурентов-гипотез всё ещё \
                 несколько — сначала разводящий вопрос, который отделит их словами \
                 пользователя."
                    .to_string(),
            )
        } else {
            (
                "deepen_e3".to_string(),
                "Готовность к лечению пока не подтверждена: единая глубинная боль ещё \
                 не вскрыта — сдвигаем сцену на шаг глубже."
                    .to_string(),
            )
        }
    } else if active_count >= 2 && patch_move == "deepen_e3" {
        (
            "split_hypotheses".to_string(),
            "При двух и более активных гипотезах углубление сцены раньше разводки \
             запутает картину — сначала разводящий вопрос."
                .to_string(),
        )
    } else if !state.immersion_done && active_count == 1 {
        ("immerse_e9".to_string(), String::new())
    } else if (patch_move == "clarify_e6" || patch_move == "probe_element") && core_ready {
        // Защита закрыта — добор e6/защиты бессмысленен; двигаем гипотезы.
        if active_count >= 2 {
            (
                "split_hypotheses".to_string(),
                "Защитный слой уже собран — добор элементов отменён, \
                 разводим конкурирующие гипотезы."
                    .to_string(),
            )
        } else {
            (
                "deepen_e3".to_string(),
                "Защитный слой уже собран — добор элементов отменён, \
                 сдвигаем сцену глубже."
                    .to_string(),
            )
        }
    } else {
        (patch_move.clone(), String::new())
    };
    if effective_move == "immerse_e9" {
        state.immersion_done = true;
        // Первое погружение только одно: повторный immerse_e9 от аналитика
        // больше не должен проходить гейтом.
    }

    // 7) Стадия по состоянию ПОСЛЕ применения шага.
    let stage = state.stage();

    // При переопределении шага гейтом прежний move_focus относится к другому
    // шагу и создаёт противоречивое задание для speaker.
    let move_focus = if pattern_found || effective_move != patch_move {
        String::new()
    } else {
        string_field(patch, "move_focus").trim().to_string()
    };

    Ok(StepOutcome {
        pattern_found,
        stage,
        effective_move,
        gate_note,
        move_focus,
    })
}

// ───────────────────────── replay signal-сообщений чата ─────────────────────────

/// Полезная нагрузка signal-сообщения психотерапевта 2.0.
enum SignalPayload {
    AnalystPatch(Value),
    VerifierVerdicts(Value),
}

/// Извлечение полезной нагрузки из content signal-сообщения. Поддерживается
/// обёртка `{"analyst_patch": {...}}` / `{"verifier_verdicts": {...}}` (формат
/// signal-сообщений сессии) и bus-пара `{"key": ..., "value": ...}`. Чужие и
/// не-JSON сигналы → None: replay их пропускает.
fn signal_payload(content: &str) -> Option<SignalPayload> {
    let value: Value = serde_json::from_str(content.trim()).ok()?;
    let obj = value.as_object()?;
    if let Some(patch) = obj.get("analyst_patch") {
        return Some(SignalPayload::AnalystPatch(patch.clone()));
    }
    if let Some(verdicts) = obj.get("verifier_verdicts") {
        return Some(SignalPayload::VerifierVerdicts(verdicts.clone()));
    }
    let key = obj.get("key").and_then(|v| v.as_str())?;
    let payload = obj.get("value")?.clone();
    match key {
        "analyst_patch" => Some(SignalPayload::AnalystPatch(payload)),
        "verifier_verdicts" => Some(SignalPayload::VerifierVerdicts(payload)),
        _ => None,
    }
}

/// Чистый replay: восстанавливает карточку кейса из signal-сообщений чата в
/// хронологическом порядке. `analyst_patch` открывает ход, `verifier_verdicts`
/// закрывает его; патч без вердиктов (верификация не требовалась) применяется
/// по следующему патчу или в конце истории; вердикты-сироты (без открытого
/// патча) пропускаются с log::warn!. Гейты — те же, что у текущего хода
/// (`apply_turn_step`), поэтому ложные подтверждения старой истории (например
/// e3 без core_ready) отсеиваются автоматически.
fn replay_signals(state: &mut CaseStateV2, signals_history: &[&ChatMessage]) -> Result<(), String> {
    let mut pending_patch: Option<Value> = None;
    for message in signals_history {
        match signal_payload(&message.content) {
            Some(SignalPayload::AnalystPatch(patch)) => {
                // Новый патч закрывает предыдущий ход без вердиктов.
                if let Some(previous) = pending_patch.take() {
                    apply_turn_step(state, &previous, None)?;
                }
                pending_patch = Some(patch);
            }
            Some(SignalPayload::VerifierVerdicts(verdicts)) => match pending_patch.take() {
                Some(patch) => {
                    apply_turn_step(state, &patch, Some(&verdicts))?;
                }
                None => {
                    log::warn!(
                        "[psycho_v2] replay: verifier_verdicts без парного analyst_patch — пропущены"
                    );
                }
            },
            None => {}
        }
    }
    if let Some(patch) = pending_patch.take() {
        apply_turn_step(state, &patch, None)?;
    }
    Ok(())
}

/// `psycho_v2_load_state`: восстановление карточки кейса чистым replay'ем
/// signal-сообщений чата (SSOT — сам JSON сессии, файла состояния на диске
/// нет). Номер хода для аналитика = state.turn + 1 — только в output;
/// ходы считает сам replay по числу пар, никакого инкремента при чтении.
pub fn load_state(args_json: &str, signals_history: &[&ChatMessage]) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полем imported_cases")?;
    let imported_raw = parsed
        .get("imported_cases")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let imported = optional_json(&imported_raw, "imported_cases")?;

    // Импорт — базовый слой (ход 0) поверх состояния по умолчанию; replay
    // ходов применяется поверх импорта.
    let mut state = CaseStateV2::default();
    if let Some(cases) = imported.as_ref() {
        apply_imported_case(&mut state, cases)?;
    }
    replay_signals(&mut state, signals_history)?;

    let has_situation = state.has_situation();
    let core_ready = state.core_ready();
    let missing = state.missing_defense_elements();
    let missing_text = missing.join(", ");
    let missing_json: Vec<String> = missing.iter().map(|s| s.to_string()).collect();
    let active_count = state.active_hypotheses().len() as u32;
    let stage = state.stage();
    let state_json = serde_json::to_string(&state)
        .map_err(|e| format!("состояние не сериализуется: {e}"))?;

    Ok(json!({
        // Номер ТЕКУЩЕГО хода для аналитика (replay насчитал прошлые ходы).
        "turn": state.turn + 1,
        "stage": stage,
        "has_situation": has_situation,
        "core_ready": core_ready,
        "missing_defense_elements": missing_json,
        "missing_defense_elements_text": missing_text,
        "active_hypotheses_count": active_count,
        "has_immersion_scene": state.immersion_done,
        "state_json": state_json,
        "confirmed_summary": confirmed_summary(&state),
        "state_summary": state_summary(&state),
    }))
}

// ───────────────────────────── psycho_v2_prepare_verify ─────────────────────────────

/// `psycho_v2_prepare_verify`: фильтрация заявок аналитика ДО верификатора.
/// Пропускаются только заявки с непустой цитатой, где (confirm И элемент ещё
/// НЕ подтверждён) ИЛИ (retract И элемент подтверждён). `claims_text` — фаервол:
/// строки заявок без гипотез и векторов.
pub fn prepare_verify(args_json: &str) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полями state, patch")?;
    let state_raw = string_field(&parsed, "state");
    let state_val = required_object(&state_raw, "state")?;
    let state: CaseStateV2 = serde_json::from_value(state_val)
        .map_err(|e| format!("state — не соответствует формату карточки кейса: {e}"))?;

    let patch_raw = string_field(&parsed, "patch");
    let patch = match optional_json(&patch_raw, "patch")? {
        Some(v) => v,
        None => {
            // Сигнала аналитика нет (шаблон не резолвился) — проверять нечего.
            return Ok(json!({
                "needs_verification": false,
                "claims_count": 0,
                "claims_text": "",
            }));
        }
    };

    let mut lines: Vec<String> = Vec::new();
    if let Some(claims) = patch.get("claims").and_then(|v| v.as_array()) {
        for claim in claims {
            let Some(obj) = claim.as_object() else { continue };
            let element = obj.get("element").and_then(|v| v.as_str()).unwrap_or("");
            let action = obj.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let quote = obj.get("quote").and_then(|v| v.as_str()).unwrap_or("").trim();
            if !E_KEYS.contains(&element) || quote.is_empty() {
                continue;
            }
            let admitted = match action {
                "confirm" => !state.confirmed.contains_key(element),
                "retract" => state.confirmed.contains_key(element),
                _ => false,
            };
            if admitted {
                lines.push(format!("- {element} ({action}): \"{quote}\""));
            }
        }
    }

    Ok(json!({
        "needs_verification": !lines.is_empty(),
        "claims_count": lines.len(),
        "claims_text": lines.join("\n"),
    }))
}

// ───────────────────────────── psycho_v2_commit_state ─────────────────────────────

/// Применение вердиктов к подтверждённым элементам: только approved-заявки;
/// e6 подтверждается ТОЛЬКО при классе "life_event" (конструктивный гейт —
/// верификатор сам обязан соблюдать правило, код делает его неоспоримым);
/// retract снимает элемент (e6 → класс "none"). Остальные подтверждённые
/// элементы не затрагиваются.
fn apply_verdicts(state: &mut CaseStateV2, verdicts: &Value) -> Result<(), String> {
    let Value::Object(obj) = verdicts else {
        return Err("verdicts обязан быть JSON-объектом".to_string());
    };
    // Класс e6 из вердикта: "unchanged" не меняет, мусор — честный Err.
    if let Some(e6_state) = obj.get("e6_state").and_then(|v| v.as_str()) {
        match e6_state {
            "unchanged" => {}
            "none" | "somatic_only" | "life_event" => state.e6_state = e6_state.to_string(),
            other => {
                return Err(format!(
                    "verdicts.e6_state \"{other}\" вне списка unchanged|none|somatic_only|life_event"
                ))
            }
        }
    }
    let Some(results) = obj.get("results").and_then(|v| v.as_array()) else {
        return Err("verdicts.results обязателен и является массивом".to_string());
    };
    let mut pending_e3: Option<String> = None;
    for result in results {
        let Value::Object(item) = result else {
            return Err("verdicts.results[i] обязан быть объектом".to_string());
        };
        let element = item.get("element").and_then(|v| v.as_str()).unwrap_or("");
        let action = item.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let approved = item.get("approved").and_then(|v| v.as_bool()).unwrap_or(false);
        let clean_text = item
            .get("clean_text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !E_KEYS.contains(&element) {
            return Err(format!(
                "verdicts.results[i].element \"{element}\" вне e1..e9"
            ));
        }
        if action != "confirm" && action != "retract" {
            return Err(format!(
                "verdicts.results[i].action \"{action}\" вне списка confirm|retract"
            ));
        }
        if !approved {
            continue; // отказ верификатора — заявка просто не подтверждается
        }
        match action {
            "confirm" => {
                if element == "e6" && state.e6_state != "life_event" {
                    continue; // гейт класса e6: подтверждение невозможно
                }
                if clean_text.is_empty() {
                    return Err(format!(
                        "verdicts.results[{element}]: approved confirm обязан иметь непустой clean_text"
                    ));
                }
                if element == "e3" {
                    pending_e3 = Some(clean_text);
                    continue;
                }
                state.confirmed.insert(
                    element.to_string(),
                    ConfirmedItem {
                        text: cap_first(&clean_text),
                        turn: state.turn,
                    },
                );
            }
            _ => {
                state.confirmed.remove(element);
                if element == "e6" {
                    state.e6_state = "none".to_string();
                }
            }
        }
    }
    // Гейт e3 (neurosis_architecture.md): проверяется после остальных заявок,
    // чтобы результат не зависел от порядка элементов в массиве results.
    if let Some(clean_text) = pending_e3 {
        if state.core_ready() {
            state.confirmed.insert(
                "e3".to_string(),
                ConfirmedItem {
                    text: cap_first(&clean_text),
                    turn: state.turn,
                },
            );
        }
    }
    Ok(())
}

/// Upsert гипотез по vector_id: новый вектор — добавление, существующий —
/// обновление status/evidence; не упомянутые сохраняются.
fn apply_hypotheses_updates(state: &mut CaseStateV2, patch: &Value) -> Result<(), String> {
    let Some(updates) = patch.get("hypotheses_updates").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    for update in updates {
        let Value::Object(item) = update else {
            return Err("hypotheses_updates[i] обязан быть объектом".to_string());
        };
        let vector_id = item
            .get("vector_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if pattern_vector(vector_id).is_none() {
            return Err(format!(
                "hypotheses_updates[i].vector_id \"{vector_id}\" отсутствует в каталоге 9 векторов"
            ));
        }
        let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if status != "active" && status != "ruled_out" {
            return Err(format!(
                "hypotheses_updates[i].status \"{status}\" вне списка active|ruled_out"
            ));
        }
        let updated = HypothesisItem {
            vector_id: vector_id.to_string(),
            status: status.to_string(),
            evidence_for: string_field(update, "evidence_for"),
            evidence_against: string_field(update, "evidence_against"),
        };
        match state
            .hypotheses
            .iter_mut()
            .find(|h| h.vector_id == updated.vector_id)
        {
            Some(existing) => *existing = updated,
            None => state.hypotheses.push(updated),
        }
    }
    Ok(())
}

/// Append-only тег сцены: trim, дедуп без регистра; старые углы НЕ удаляются
/// (ТЗ: модель не перезаписывает историю проб). На первом ходе ассистент ещё
/// не показывал ни одной сцены — add_angle при turn <= 1 отбрасывается.
fn apply_add_angle(state: &mut CaseStateV2, patch: &Value) -> Result<(), String> {
    if state.turn <= 1 {
        return Ok(());
    }
    let angle = string_field(patch, "add_angle");
    let trimmed = angle.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let known = state
        .tried_angles
        .iter()
        .any(|a| a.to_lowercase() == trimmed.to_lowercase());
    if !known {
        state.tried_angles.push(trimmed.to_string());
    }
    Ok(())
}

/// `psycho_v2_commit_state` — шаг текущего хода через [`apply_turn_step`]
/// (тот же SSOT, что у replay). На диск ничего не пишет: единственный
/// источник правды — сам JSON чата, и следующий ход восстановит состояние
/// replay'ем signal-сообщений, включая результат этого шага.
pub fn commit_state(args_json: &str) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полями state, patch, verdicts")?;
    let state_raw = string_field(&parsed, "state");
    let state_val = required_object(&state_raw, "state")?;
    let mut state: CaseStateV2 = serde_json::from_value(state_val)
        .map_err(|e| format!("state — не соответствует формату карточки кейса: {e}"))?;

    let patch_raw = string_field(&parsed, "patch");
    let patch = optional_json(&patch_raw, "patch")?.unwrap_or(json!({}));

    // Литерал шаблона/пусто = верификатор на этом ходе не работал.
    let verdicts_raw = string_field(&parsed, "verdicts");
    let verdicts = optional_json(&verdicts_raw, "verdicts")?;

    let step = apply_turn_step(&mut state, &patch, verdicts.as_ref())?;

    // case_report — СТРОГО формат psycho.rs (build_case_json/save_neurosis_case
    // читают его без изменений): target, типы "1".."9"|"none", e1..e9 текст|false.
    let (pattern_vector_literal, core_type, floor1_type, floor0_type) = if step.pattern_found {
        let literal = state
            .active_hypotheses()
            .first()
            .map(|h| h.vector_id.clone())
            .expect("pattern_found без активной гипотезы");
        let digits = pattern_vector(&literal).expect("валидация по каталогу прошла");
        (
            literal,
            digits[0].to_string(),
            digits[1].to_string(),
            digits[2].to_string(),
        )
    } else {
        ("none".to_string(), "none".to_string(), "none".to_string(), "none".to_string())
    };
    let mut report = serde_json::Map::new();
    report.insert("target".to_string(), json!(state.target));
    report.insert("core_type".to_string(), json!(core_type));
    report.insert("floor1_type".to_string(), json!(floor1_type));
    report.insert("floor0_type".to_string(), json!(floor0_type));
    for key in E_KEYS {
        let value = match state.confirmed.get(key) {
            Some(item) => json!(item.text),
            None => json!(false),
        };
        report.insert(key.to_string(), value);
    }
    let case_report = Value::Object(report);

    Ok(json!({
        "pattern_found": step.pattern_found,
        "stage": step.stage,
        "effective_move": step.effective_move,
        "move_focus": step.move_focus,
        "gate_note": step.gate_note,
        "speaker_context": speaker_context(&state, &step.effective_move),
        "pattern_vector": pattern_vector_literal,
        "core_type": core_type,
        "floor1_type": floor1_type,
        "floor0_type": floor0_type,
        "case_report": case_report,
    }))
}

// ───────────────────────────── psycho_v2_read_stage_card ─────────────────────────────

/// `psycho_v2_read_stage_card`: секция `## <move_type>` из базы карточек
/// этапов. Резолв от корня `agents/` с запретом выхода (escape-proof).
pub fn read_stage_card(args_json: &str, agents_root: &Path) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полями file, move_type")?;
    let rel = parsed
        .get("file")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "file обязателен (путь внутри agents/, например psychotherapist_v2/database/stage_cards.md)".to_string())?;
    let move_type = parsed
        .get("move_type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "move_type обязателен (id шага из commit_state.effective_move)".to_string())?;
    let path = resolve_agents_file(agents_root, rel)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("файл {} не прочитан: {e}", path.display()))?;
    let card_content = read_section(&content, &format!("## {move_type}"))?;
    Ok(json!({ "card_content": card_content }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = "Core 5 | Protection 7 | Symptom 1";
    const V2: &str = "Core 1 | Protection 4 | Symptom 2";

    fn hypothesis(id: &str, status: &str, for_ev: &str, against: &str) -> HypothesisItem {
        HypothesisItem {
            vector_id: id.to_string(),
            status: status.to_string(),
            evidence_for: for_ev.to_string(),
            evidence_against: against.to_string(),
        }
    }

    fn patch_json(claims: Value, hypotheses: Value, move_type: &str) -> String {
        json!({
            "target_update": "",
            "claims": claims,
            "hypotheses_updates": hypotheses,
            "add_angle": "",
            "move_type": move_type,
            "move_focus": "фокус хода",
        })
        .to_string()
    }

    /// Состояние с закрытыми гейтами: мишень, e6 = life_event, подтверждены все e1..e9.
    fn full_state(target: &str) -> CaseStateV2 {
        let mut state = CaseStateV2::default();
        state.target = target.to_string();
        state.e6_state = "life_event".to_string();
        for key in E_KEYS {
            state
                .confirmed
                .insert(key.to_string(), ConfirmedItem { text: format!("Текст {key}"), turn: 1 });
        }
        state
    }

    // ── signal-сообщения чата (SSOT replay) ──

    fn signal_msg(content: &str) -> ChatMessage {
        ChatMessage {
            id: None,
            msg_type: "signal".to_string(),
            content: content.to_string(),
            sub_calls: None,
            author: Some("test".to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: None,
            author_name: None,
        }
    }

    fn analyst_msg(patch: &Value) -> ChatMessage {
        signal_msg(&json!({ "analyst_patch": patch }).to_string())
    }

    fn verifier_msg(verdicts: &Value) -> ChatMessage {
        signal_msg(&json!({ "verifier_verdicts": verdicts }).to_string())
    }

    fn load_from(history: &[ChatMessage], imported_cases: &str) -> Value {
        let signals: Vec<&ChatMessage> = history.iter().collect();
        let args = json!({ "imported_cases": imported_cases }).to_string();
        load_state(&args, &signals).expect("load_state replay")
    }

    fn parse_state(out: &Value) -> CaseStateV2 {
        serde_json::from_str(out["state_json"].as_str().expect("state_json"))
            .expect("state_json — JSON кейса")
    }

    // ── ngm_side ──

    #[test]
    fn ngm_side_rules_for_all_handedness() {
        for (hand, needle) in [
            ("right", "правая сторона тела (ведущая) = Сторона Партнёра"),
            ("left", "левая сторона тела (ведущая) = Сторона Партнёра"),
            ("unknown", "правило сторон не применяется"),
        ] {
            let out = ngm_side(&json!({ "handedness": hand }).to_string()).expect("правило сторон");
            let rule = out["polarity_rule"].as_str().unwrap();
            assert!(rule.contains(needle), "{hand}: {rule}");
        }
        let err = ngm_side(&json!({ "handedness": "обе" }).to_string()).unwrap_err();
        assert!(err.contains("right|left|unknown"), "{err}");
    }

    // ── load_state (SSOT replay) ──

    #[test]
    fn replay_empty_history_starts_at_turn_one_gather_e6() {
        let out = load_from(&[], "");
        assert_eq!(out["turn"], 1, "пустая история — первый ход");
        assert_eq!(out["stage"], "gather_e6");
        assert_eq!(out["has_situation"], false);
        assert_eq!(out["core_ready"], false);
        assert_eq!(out["active_hypotheses_count"], 0);
        assert_eq!(out["has_immersion_scene"], false);
        assert_eq!(parse_state(&out), CaseStateV2::default());
    }

    #[test]
    fn load_state_applies_import_case_without_double_increment() {
        let case = json!({
            "target": "страх потери работы",
            "core_type": 5, "floor1_type": 7, "floor0_type": 1,
            "e1": "Гнев на начальника", "e6": "Сын ушёл из дома", "e3": false,
        });
        let imported = json!([{ "file_name": "кейс.json", "origin": "test", "case": case }]).to_string();

        let first = load_from(&[], &imported);
        assert_eq!(first["turn"], 1, "первый ход = state.turn(0) + 1");
        assert_eq!(first["has_situation"], true, "e6 импортирован как life_event");
        assert_eq!(first["core_ready"], false, "защита {{e1,e2,e5,e8,e9}} не полна");
        assert_eq!(first["stage"], "gather_defense");
        assert_eq!(first["missing_defense_elements_text"], "e2, e5, e8, e9");
        assert_eq!(parse_state(&first).confirmed.len(), 2, "e1 и e6 из импорта");

        // Повторная загрузка детерминирована: turn не растёт, импорт не дублируется.
        let second = load_from(&[], &imported);
        assert_eq!(second["turn"], 1);
        assert_eq!(parse_state(&second).confirmed.len(), 2, "импорт не задублировался");
    }

    #[test]
    fn load_state_summary_firewall_no_hypotheses_in_confirmed() {
        // Ход 1: e1 подтверждён вердиктом, V1 активна, мишень задана.
        let patch1 = json!({
            "target_update": "Страх потери",
            "claims": [{ "element": "e1", "action": "confirm", "quote": "цитата" }],
            "hypotheses_updates": [{ "vector_id": V1, "status": "active", "evidence_for": "совпадение", "evidence_against": "" }],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": ""
        });
        let verdicts1 = json!({
            "e6_state": "unchanged",
            "results": [{ "element": "e1", "action": "confirm", "approved": true, "clean_text": "текст e1" }]
        });
        // Ход 2: тег сцены «сцена лифта».
        let patch2 = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "сцена лифта", "move_type": "clarify_e6", "move_focus": ""
        });
        let history = [analyst_msg(&patch1), verifier_msg(&verdicts1), analyst_msg(&patch2)];
        let out = load_from(&history, "");
        assert_eq!(out["turn"], 3, "два хода в истории → текущий третий");

        let confirmed = out["confirmed_summary"].as_str().unwrap();
        assert!(confirmed.contains("Мишень: Страх потери"), "{confirmed}");
        assert!(confirmed.contains("e1 (ход 1): Текст e1"), "{confirmed}");
        assert!(!confirmed.contains(V1), "фаервол: векторы запрещены в confirmed_summary");
        assert!(!confirmed.contains("active"), "фаервол: статусы гипотез запрещены: {confirmed}");

        let full = out["state_summary"].as_str().unwrap();
        assert!(full.contains(V1), "state_summary полная — векторы видит только аналитик");
        assert!(full.contains("сцена лифта"), "углы сцен в полной сводке");
    }

    #[test]
    fn signal_payload_accepts_bus_wrapper_and_skips_foreign_signals() {
        let patch = json!({
            "target_update": "Страх потери", "claims": [], "hypotheses_updates": [],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": ""
        });
        let history = [
            signal_msg("не json"),
            signal_msg(&json!({ "some_other_signal": true }).to_string()),
            signal_msg(&json!({ "key": "analyst_patch", "value": patch }).to_string()),
        ];
        let out = load_from(&history, "");
        assert_eq!(out["turn"], 2, "один применённый ход из key/value-обёртки");
        assert_eq!(parse_state(&out).target, "Страх потери");

        // Чужой сигнал с ключом другого агента — пропуск.
        assert!(signal_payload(&json!({ "key": "tarot_draw", "value": {} }).to_string()).is_none());
    }

    // ── prepare_verify ──

    #[test]
    fn prepare_verify_filters_and_hides_hypotheses() {
        let mut state = CaseStateV2::default();
        state.confirmed.insert(
            "e1".to_string(),
            ConfirmedItem { text: "Есть".to_string(), turn: 1 },
        );
        let patch = json!({
            "target_update": "",
            "claims": [
                { "element": "e1", "action": "confirm", "quote": "дубль подтверждённого" },
                { "element": "e2", "action": "confirm", "quote": "" },
                { "element": "e2", "action": "confirm", "quote": "валидная заявка" },
                { "element": "e1", "action": "retract", "quote": "пользователь опроверг" },
                { "element": "e6", "action": "confirm", "quote": "плохая жизнь" },
                { "element": "e42", "action": "confirm", "quote": "вне e1..e9" }
            ],
            "hypotheses_updates": [{ "vector_id": V1, "status": "active", "evidence_for": "x", "evidence_against": "" }],
            "add_angle": "",
            "move_type": "clarify_e6",
            "move_focus": ""
        });
        let args = json!({
            "state": serde_json::to_string(&state).unwrap(),
            "patch": patch.to_string(),
        })
        .to_string();
        let out = prepare_verify(&args).expect("подготовка заявок");
        assert_eq!(out["needs_verification"], true);
        assert_eq!(out["claims_count"], 3, "дубль, пустая цитата и e42 отфильтрованы");
        let text = out["claims_text"].as_str().unwrap();
        assert!(text.contains("- e2 (confirm): \"валидная заявка\""), "{text}");
        assert!(text.contains("- e1 (retract): \"пользователь опроверг\""), "{text}");
        assert!(text.contains("- e6 (confirm): \"плохая жизнь\""), "{text}");
        assert!(!text.contains(V1), "фаервол: гипотезы не уходят верификатору");
        assert!(
            !text.contains("- e1 (confirm)"),
            "дубль подтверждённого не попал: {text}"
        );
    }

    #[test]
    fn prepare_verify_without_patch_signal_is_empty() {
        let state = serde_json::to_string(&CaseStateV2::default()).unwrap();
        let args = json!({
            "state": state,
            // литерал неразрезолвленного шаблона — сигнала нет
            "patch": "{{ signals.analyst_patch }}",
        })
        .to_string();
        let out = prepare_verify(&args).expect("без патча — не ошибка");
        assert_eq!(out["needs_verification"], false);
        assert_eq!(out["claims_count"], 0);
        assert_eq!(out["claims_text"], "");
    }

    // ── replay vs commit ──

    fn commit_args(state: &CaseStateV2, patch: &str, verdicts: &str) -> String {
        json!({
            "state": serde_json::to_string(state).unwrap(),
            "patch": patch,
            "verdicts": verdicts,
        })
        .to_string()
    }

    fn verdicts_json(e6_state: &str, results: Value) -> String {
        json!({ "e6_state": e6_state, "results": results }).to_string()
    }

    #[test]
    fn replay_pairs_restore_same_state_as_sequential_steps() {
        // Ход 1 (без верификации): мишень, e1-заявка (не применяется без
        // вердиктов), V1 активна.
        let patch1 = json!({
            "target_update": "Страх потери",
            "claims": [{ "element": "e1", "action": "confirm", "quote": "цитата" }],
            "hypotheses_updates": [{ "vector_id": V1, "status": "active", "evidence_for": "тяжесть", "evidence_against": "" }],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": "фокус"
        });
        // Ход 2 (с верификацией): e2 подтверждён, V2 активна, тег сцены.
        let patch2 = json!({
            "target_update": "", "claims": [{ "element": "e2", "action": "confirm", "quote": "цитата 2" }],
            "hypotheses_updates": [{ "vector_id": V2, "status": "active", "evidence_for": "страх", "evidence_against": "" }],
            "add_angle": "сцена лифта", "move_type": "split_hypotheses", "move_focus": "фокус 2"
        });
        let verdicts2 = json!({
            "e6_state": "unchanged",
            "results": [{ "element": "e2", "action": "confirm", "approved": true, "clean_text": "текст e2" }]
        });

        // Эталон: последовательные шаги того же apply_turn_step.
        let mut sequential = CaseStateV2::default();
        apply_turn_step(&mut sequential, &patch1, None).unwrap();
        apply_turn_step(&mut sequential, &patch2, Some(&verdicts2)).unwrap();

        // Чат: ход 1 — только патч (без вердиктов), ход 2 — патч + вердикты.
        let history = [analyst_msg(&patch1), analyst_msg(&patch2), verifier_msg(&verdicts2)];
        let out = load_from(&history, "");
        assert_eq!(parse_state(&out), sequential, "replay пар восстанавливает то же состояние");
        assert_eq!(out["turn"], 3, "два хода в истории → текущий третий");
        assert_eq!(out["active_hypotheses_count"], 2);
        assert_eq!(parse_state(&out).confirmed["e2"].text, "Текст e2");
        assert!(!parse_state(&out).confirmed.contains_key("e1"), "без вердиктов заявка не применена");

        // Сирота-вердикт без открытого патча пропускается (warn), состояние не меняется.
        let orphan_history = [
            verifier_msg(&json!({ "e6_state": "life_event", "results": [] })),
            analyst_msg(&patch1),
            analyst_msg(&patch2),
            verifier_msg(&verdicts2),
        ];
        assert_eq!(parse_state(&load_from(&orphan_history, "")), sequential);
    }

    #[test]
    fn replay_truncation_rolls_back_last_turn() {
        // Ход 1: верификация закрывает ситуацию и защиту; гипотез ещё нет.
        let patch1 = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": "фокус 1"
        });
        let mut results1 = vec![json!({ "element": "e6", "action": "confirm", "approved": true, "clean_text": "сын ушёл" })];
        for key in DEFENSE_PREREQS {
            results1.push(json!({ "element": key, "action": "confirm", "approved": true, "clean_text": format!("текст {key}") }));
        }
        let verdicts1 = json!({ "e6_state": "life_event", "results": results1 });
        // Ход 2: V1 активна, тег сцены; гейт делает immerse_e9 → immersion_done.
        let patch2 = json!({
            "target_update": "", "claims": [],
            "hypotheses_updates": [{ "vector_id": V1, "status": "active", "evidence_for": "совпадение", "evidence_against": "" }],
            "add_angle": "сцена лифта", "move_type": "probe_element", "move_focus": "фокус 2"
        });
        // Ход 3: e3 подтверждён вердиктом, ещё один тег сцены.
        let patch3 = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "сцена кухни", "move_type": "deepen_e3", "move_focus": "фокус 3"
        });
        let verdicts3 = json!({
            "e6_state": "unchanged",
            "results": [{ "element": "e3", "action": "confirm", "approved": true, "clean_text": "глубинная боль" }]
        });

        let full_history = [
            analyst_msg(&patch1), verifier_msg(&verdicts1),
            analyst_msg(&patch2), // ход 2 без верификации
            analyst_msg(&patch3), verifier_msg(&verdicts3),
        ];
        let full = parse_state(&load_from(&full_history, ""));
        assert_eq!(full.turn, 3);
        assert!(full.immersion_done, "ход 2 — immerse_e9");
        assert_eq!(full.hypotheses.len(), 1);
        assert_eq!(full.tried_angles, vec!["сцена лифта", "сцена кухни"]);
        assert!(full.confirmed.contains_key("e3"));

        // Усечение последнего хода (удалены analyst_patch3 + verifier_verdicts3):
        // откатываются e3 и тег «сцена кухни», ход 2 остаётся.
        let cut3 = parse_state(&load_from(&full_history[..3], ""));
        assert_eq!(cut3.turn, 2);
        assert!(cut3.immersion_done);
        assert_eq!(cut3.hypotheses.len(), 1);
        assert_eq!(cut3.tried_angles, vec!["сцена лифта"]);
        assert!(!cut3.confirmed.contains_key("e3"));

        // Усечение до первого хода: откатываются гипотезы, immersion_done и угол хода 2.
        let cut1 = parse_state(&load_from(&full_history[..2], ""));
        assert_eq!(cut1.turn, 1);
        assert!(!cut1.immersion_done);
        assert!(cut1.hypotheses.is_empty());
        assert!(cut1.tried_angles.is_empty());
        assert!(cut1.confirmed.contains_key("e6"), "ход 1 остаётся");
        assert!(!cut1.confirmed.contains_key("e3"));
    }

    #[test]
    fn replay_filters_legacy_false_e3_without_core_ready() {
        let patch = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": ""
        });
        // Старая история могла подтвердить e3 до гейта core_ready — replay
        // прогоняет вердикты через те же гейты и отсеивает ложное подтверждение.
        let verdicts = json!({
            "e6_state": "unchanged",
            "results": [
                { "element": "e3", "action": "confirm", "approved": true, "clean_text": "ложный e3" },
                { "element": "e6", "action": "confirm", "approved": true, "clean_text": "ложный e6" }
            ]
        });
        let history = [analyst_msg(&patch), verifier_msg(&verdicts)];
        let out = load_from(&history, "");
        let state = parse_state(&out);
        assert!(!state.confirmed.contains_key("e3"), "e3 без core_ready отсеян replay'ем");
        assert!(!state.confirmed.contains_key("e6"), "e6 без класса life_event не подтверждается");
        assert_eq!(out["core_ready"], false);
        assert_eq!(state.turn, 1);
    }

    // ── commit_state ──

    #[test]
    fn commit_state_turn_and_verdicts_and_no_self_confirm() {
        let state = CaseStateV2::default();

        // Вердиктов нет (шаблон-литерал) → claims аналитика НЕ применяются.
        let patch_val = serde_json::from_str::<Value>(&patch_json(
            json!([{ "element": "e6", "action": "confirm", "quote": "сын ушёл" }]),
            json!([{ "vector_id": V1, "status": "active", "evidence_for": "тяжесть", "evidence_against": "" }]),
            "clarify_e6",
        ))
        .unwrap();
        let patch = patch_val.to_string();
        let out = commit_state(&commit_args(&state, &patch, "{{ signals.verifier_verdicts }}"))
            .expect("commit без вердиктов");
        assert_eq!(out["effective_move"], "clarify_e6");

        // Ход 1 в чате: только analyst_patch (без вердиктов) → replay даёт то же.
        let after1 = parse_state(&load_from(&[analyst_msg(&patch_val)], ""));
        assert_eq!(after1.turn, 1, "turn инкрементирован ровно один раз");
        assert!(after1.confirmed.is_empty(), "фаервол: без вердиктов заявки не применяются");
        assert_eq!(after1.hypotheses.len(), 1, "гипотезы применяются без вердиктов");

        // Ход 2: вердиктор одобрил e6 как life_event.
        let patch2_val = serde_json::from_str::<Value>(&patch_json(json!([]), json!([]), "probe_element")).unwrap();
        let verdicts2 = serde_json::from_str::<Value>(&verdicts_json(
            "life_event",
            json!([{ "element": "e6", "action": "confirm", "approved": true, "clean_text": "сын ушёл из дома" }]),
        ))
        .unwrap();
        let out2 = commit_state(&commit_args(&after1, &patch2_val.to_string(), &verdicts2.to_string())).unwrap();
        assert_eq!(out2["effective_move"], "probe_element", "ситуация есть, защита не полна");

        // Два хода чата: ход 1 — патч, ход 2 — патч + вердикты.
        let history = [
            analyst_msg(&patch_val),
            analyst_msg(&patch2_val),
            verifier_msg(&verdicts2),
        ];
        let after2 = parse_state(&load_from(&history, ""));
        assert_eq!(after2.turn, 2);
        assert_eq!(after2.confirmed["e6"].text, "Сын ушёл из дома");
        assert_eq!(after2.e6_state, "life_event");
        assert!(after2.has_situation());
    }

    #[test]
    fn commit_state_somatic_e6_cannot_confirm() {
        let mut state = CaseStateV2::default();
        let patch = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": ""
        });
        let verdicts = json!({
            "e6_state": "somatic_only",
            "results": [{ "element": "e6", "action": "confirm", "approved": true, "clean_text": "давление в груди" }]
        });
        apply_turn_step(&mut state, &patch, Some(&verdicts)).unwrap();
        assert!(!state.confirmed.contains_key("e6"), "somatic_only не подтверждает e6");
        assert_eq!(state.e6_state, "somatic_only");
    }

    #[test]
    fn commit_state_rejects_early_heal_and_splits() {
        // Все гейты закрыты, но 2 активных гипотезы → развилка, не лечение.
        let mut state = full_state("Страх потери");
        state.hypotheses = vec![
            hypothesis(V1, "active", "тяжесть требований", ""),
            hypothesis(V2, "active", "страх осуждения", ""),
        ];

        let patch = patch_json(json!([]), json!([]), "ready_to_heal");
        let out = commit_state(&commit_args(&state, &patch, "")).unwrap();
        assert_eq!(out["pattern_found"], false, "2 активных гипотезы не закрывают кейс");
        assert_eq!(out["effective_move"], "split_hypotheses");
        let note = out["gate_note"].as_str().unwrap();
        assert!(!note.is_empty(), "пользователь должен видеть пояснение, а не провал");
        let context = out["speaker_context"].as_str().unwrap();
        assert!(
            context.contains("Скрытая суть ведущей гипотезы для проверки в живой сцене (без вариантов на выбор):"),
            "{context}"
        );
        assert!(!context.contains("Развилка"), "{context}");
        // Фаервол спикера: без нумерованных вариантов на выбор и номеров типов.
        assert!(!context.contains("1)"), "{context}");
        assert!(!context.contains("2)"), "{context}");
        assert!(!context.contains("Core 5"), "{context}");

        // Углубление при 2+ активных тоже переезжает в развилку.
        let patch2 = patch_json(json!([]), json!([]), "deepen_e3");
        let out2 = commit_state(&commit_args(&state, &patch2, "")).unwrap();
        assert_eq!(out2["effective_move"], "split_hypotheses");
        assert_eq!(out2["move_focus"], "", "при переопределении шага старый move_focus очищается");
    }

    #[test]
    fn speaker_context_split_has_no_numbered_choices_and_no_vectors() {
        let mut state = full_state("Страх потери");
        state.hypotheses = vec![
            hypothesis(V1, "active", "тяжесть требований", ""),
            hypothesis(V2, "active", "страх осуждения", ""),
        ];
        let context = speaker_context(&state, "split_hypotheses");
        assert!(
            context.contains(
                "Скрытая суть ведущей гипотезы для проверки в живой сцене (без вариантов на выбор): тяжесть требований; альтернативная грань для сверки по реакции: страх осуждения"
            ),
            "{context}"
        );
        assert!(!context.contains("1)"), "варианты на выбор запрещены: {context}");
        assert!(!context.contains("2)"), "варианты на выбор запрещены: {context}");
        assert!(!context.contains("Развилка"), "{context}");
        assert!(!context.contains("Core 5"), "имя вектора запрещено: {context}");
        assert!(!context.contains("Core 1"), "имя вектора запрещено: {context}");
        assert!(!context.contains("Protection"), "номер типа запрещён: {context}");
        assert!(!context.contains("Symptom"), "номер типа запрещён: {context}");
    }

    #[test]
    fn commit_state_e3_requires_core_ready_and_ignores_turn1_angle() {
        let mut state = CaseStateV2::default();
        let patch = json!({
            "target_update": "",
            "claims": [],
            "hypotheses_updates": [],
            "add_angle": "тег до первой сцены",
            "move_type": "clarify_e6",
            "move_focus": "фокус"
        });
        let verdicts = json!({
            "e6_state": "unchanged",
            "results": [{ "element": "e3", "action": "confirm", "approved": true, "clean_text": "тест e3" }]
        });
        apply_turn_step(&mut state, &patch, Some(&verdicts)).unwrap();
        assert_eq!(state.turn, 1);
        assert!(!state.confirmed.contains_key("e3"), "e3 без core_ready запрещён");
        assert!(state.tried_angles.is_empty(), "на первом ходе показанных сцен ещё нет");

        // Если все предпосылки и e3 одобрены в одном пакете (e3 стоит первым) — e3 принимается.
        let mut results = vec![json!({ "element": "e3", "action": "confirm", "approved": true, "clean_text": "тест e3" })];
        results.push(json!({ "element": "e6", "action": "confirm", "approved": true, "clean_text": "тест e6" }));
        for key in DEFENSE_PREREQS {
            results.push(json!({ "element": key, "action": "confirm", "approved": true, "clean_text": format!("тест {key}") }));
        }
        let full_verdicts = json!({ "e6_state": "life_event", "results": results });
        let mut state2 = CaseStateV2::default();
        let empty_patch = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": ""
        });
        apply_turn_step(&mut state2, &empty_patch, Some(&full_verdicts)).unwrap();
        assert!(state2.core_ready());
        assert!(state2.confirmed.contains_key("e3"));
    }

    #[test]
    fn commit_state_pattern_found_matches_psycho_case_format() {
        let mut state = full_state("Страх потери работы");
        state.hypotheses = vec![hypothesis(V1, "active", "совпадение", "")];

        let patch = patch_json(json!([]), json!([]), "ready_to_heal");
        let out = commit_state(&commit_args(&state, &patch, "")).unwrap();
        assert_eq!(out["pattern_found"], true);
        assert_eq!(out["effective_move"], "ready_to_heal");
        assert_eq!(out["core_type"], "5");
        assert_eq!(out["floor1_type"], "7");
        assert_eq!(out["floor0_type"], "1");
        assert_eq!(out["move_focus"], "", "фокус на лечении пуст");

        // Совместимость с psycho.rs: case_report проходит build_case_json
        // (его же использует save_neurosis_case в графе v2).
        let case_report = out["case_report"].clone();
        let case_json = super::super::psycho::build_case_json(&case_report)
            .expect("case_report совместим с psycho.rs");
        assert_eq!(case_json.target, "Страх потери работы");
        assert_eq!(case_json.core_type, 5);
    }

    #[test]
    fn commit_state_upserts_hypotheses_and_dedups_angles() {
        let mut state = CaseStateV2::default();
        state.turn = 1;
        state.hypotheses = vec![hypothesis(V1, "active", "старое доказательство", "")];

        let patch = json!({
            "target_update": "новая мишень",
            "claims": [],
            "hypotheses_updates": [
                { "vector_id": V1, "status": "ruled_out", "evidence_for": "", "evidence_against": "пользователь опроверг" },
                { "vector_id": V2, "status": "active", "evidence_for": "новое совпадение", "evidence_against": "" }
            ],
            "add_angle": "Сцена лифта",
            "move_type": "clarify_e6",
            "move_focus": ""
        });
        let out = apply_turn_step(&mut state, &patch, None).expect("шаг с гипотезами");
        assert!(!out.pattern_found);
        assert_eq!(state.target, "Новая мишень");
        assert_eq!(state.hypotheses.len(), 2, "upsert без дублирования");
        assert_eq!(state.hypotheses[0].status, "ruled_out");
        assert_eq!(state.hypotheses[0].evidence_against, "пользователь опроверг");
        assert_eq!(state.hypotheses[0].evidence_for, "", "evidence обновлён целиком");
        assert_eq!(state.tried_angles, vec!["Сцена лифта"]);

        // Дубль тега (без регистра) не добавляется, история не удаляется.
        let patch2 = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "сцена ЛИФТА", "move_type": "clarify_e6", "move_focus": ""
        });
        apply_turn_step(&mut state, &patch2, None).unwrap();
        assert_eq!(state.tried_angles.len(), 1, "дедуп без регистра");
        assert_eq!(state.turn, 3);
    }

    #[test]
    fn commit_state_honest_errors_on_garbage() {
        let state = CaseStateV2::default();
        // Мусорный vector_id.
        let bad_vec = json!({
            "target_update": "", "claims": [],
            "hypotheses_updates": [{ "vector_id": "мусор", "status": "active", "evidence_for": "", "evidence_against": "" }],
            "add_angle": "", "move_type": "clarify_e6", "move_focus": ""
        });
        let err = commit_state(&commit_args(&state, &bad_vec.to_string(), "")).unwrap_err();
        assert!(err.contains("каталоге 9 векторов"), "{err}");

        // Мусорный move_type.
        let bad_move = json!({
            "target_update": "", "claims": [], "hypotheses_updates": [],
            "add_angle": "", "move_type": "лечить_срочно", "move_focus": ""
        });
        let err = commit_state(&commit_args(&state, &bad_move.to_string(), "")).unwrap_err();
        assert!(err.contains("move_type"), "{err}");

        // Мусорный (не шаблон, не JSON) verdicts — честный Err, а не тишина.
        let err = commit_state(&commit_args(&state, &patch_json(json!([]), json!([]), "clarify_e6"), "мусор")).unwrap_err();
        assert!(err.contains("verdicts"), "{err}");
    }

    // ── read_stage_card ──

    #[test]
    fn stage_cards_read_real_sections() {
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        for move_type in ["clarify_e6", "probe_element", "split_hypotheses", "immerse_e9", "deepen_e3"] {
            let args = json!({
                "file": "psychotherapist_v2/database/stage_cards.md",
                "move_type": move_type,
            })
            .to_string();
            let out = read_stage_card(&args, &agents)
                .unwrap_or_else(|e| panic!("карточка {move_type}: {e}"));
            let content = out["card_content"].as_str().unwrap();
            assert!(content.contains(move_type), "секция {move_type}: {content}");
        }
        // Несуществующая секция — честный Err.
        let args = json!({
            "file": "psychotherapist_v2/database/stage_cards.md",
            "move_type": "no_such_move",
        })
        .to_string();
        assert!(read_stage_card(&args, &agents).is_err());
        // Escape за пределы agents/ — отказ.
        let args = json!({
            "file": "../../secrets.md",
            "move_type": "clarify_e6",
        })
        .to_string();
        assert!(read_stage_card(&args, &agents).is_err());
    }

    /// Инвариант стадий: stage — производная состояния, все 6 значений
    /// достижимы из корректных состояний (гейт-порядок ТЗ).
    #[test]
    fn stages_are_state_derived_in_order() {
        let empty = CaseStateV2::default();
        assert_eq!(empty.stage(), "gather_e6");

        let mut st = empty.clone();
        st.e6_state = "life_event".to_string();
        st.confirmed.insert("e6".to_string(), ConfirmedItem { text: "T".into(), turn: 1 });
        assert_eq!(st.stage(), "gather_defense");

        for key in DEFENSE_PREREQS {
            st.confirmed.insert(key.to_string(), ConfirmedItem { text: "T".into(), turn: 1 });
        }
        assert_eq!(st.stage(), "deepen_e3", "0 активных гипотез — продолжаем разведку");

        st.hypotheses = vec![hypothesis(V1, "active", "", "")];
        assert_eq!(st.stage(), "immerse_e9", "первая сцена не показана");

        st.immersion_done = true;
        assert_eq!(st.stage(), "deepen_e3", "сцена была, e3 не вскрыт");

        st.hypotheses.push(hypothesis(V2, "active", "", ""));
        assert_eq!(st.stage(), "split_hypotheses");

        st.hypotheses.pop();
        st.confirmed.insert("e3".to_string(), ConfirmedItem { text: "T".into(), turn: 5 });
        st.target = "Мишень".to_string();
        assert_eq!(st.stage(), "ready_to_heal");
    }
}
