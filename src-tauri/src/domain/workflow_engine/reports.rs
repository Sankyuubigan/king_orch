//! Инжект отчётов коллег в системный промпт узла: `inject_response`.
//!
//! # Почему отдельный модуль
//!
//! Блок «ОТВЕТЫ КОЛЛЕГ» — это ровно тот канал, через который слой иерархической
//! проверки получает результат предыдущего слоя. Стенд замеров обязан подавать
//! модели **тот же** текст, что подаёт боевая нода, иначе измеряется не боевой
//! промпт (в этом проекте такое уже стоило замера: стенд правил критерии своей
//! редакцией — см. `verdict_contract::build_verdict_prompt`).
//!
//! Поэтому сборка живёт здесь одна, а её вызывают и `execute_node`, и стенды.
//!
//! Формат блока не менялся: заголовки разделов, подпись автора и правило выбора
//! сообщения (`signal` важнее текста) — поведение, зависящее от `messages[]`,
//! поэтому подменять его в стенде нельзя.

use std::collections::HashSet;

use crate::domain::agent_manager::AgentProfile;
use crate::domain::workflow_engine::author_key::AuthorKey;
use crate::domain::workflow_engine::parser::NodeDef;
use crate::infra::{message_phase, ChatMessage};

/// Собирает блок инжекта для узла: ответы (и сигналы) перечисленных агентов.
///
/// `all_nodes` — ноды графа: по ним определяется тип вывода (`output_type`)
/// перечисленных агентов. Стенды замеров без графа передают `&[]`.
///
/// `agents`/`team` — каталог агентов и команда графа: по ним ссылка YAML
/// превращается в [`AuthorKey`] (канон `agent.id` + сырая форма для старых
/// сессий). Стенды без каталога передают `&[]`/`None` — сравнение по сырой
/// ссылке, как до 27.11.2026.
///
/// `Err` — у узла не нашлось отчёта, объявленного в `inject_response_required`
/// (жёсткая зависимость). Узел НЕ выполняется: работа вслепую — это «отупевший»
/// пайплайн, а не деградация. Необязательные ссылки (`inject_response`) при
/// отсутствии дают явную пометку `[Ответ не найден]`, как раньше.
///
/// Пустая строка — если узел ничего не инжектит; вызывающий код тогда не
/// добавляет раздел в системный промпт.
///
/// # Контракт `inject_response` (с 27.11.2026)
///
/// `inject_response` — канал **бэкенд-отчётов** (`thought`): того, чего нет в
/// истории чата. Ответы фронтенд-агентов (`output_type: frontend`, legacy
/// `message`) и так попадают в историю сессии, которая инжектится каждому
/// `llm_worker` автоматически (оркестратор), — подставлять их в блок
/// «ОТВЕТЫ КОЛЛЕГ» значит дублировать.
///
/// Контракт проверяется **валидацией графа** (`inject_response_check`,
/// `INJECT_RESPONSE_FRONTEND_AGENT`): движок не загружает граф с мёртвой связью,
/// редактор не даёт его сохранить. Здесь гварда больше нет: если нарушение всё
/// же дошло до рантайма (граф обошёл загрузку — стенд, ручной вызов), это
/// ошибка конфигурации, и она **громко логируется**, а инжект выполняется как
/// объявлено в графе — никакого тихого вырезания, из-за которого конфиг врал
/// о реальной топологии. Неразрешённые имена (агент не объявлен ни одной нодой
/// графа — стенды, внешние авторы) обрабатываются как раньше.
pub fn build_injected_reports(
    node: &NodeDef,
    messages: &[ChatMessage],
    all_nodes: &[NodeDef],
    agents: &[AgentProfile],
    team: Option<&str>,
) -> Result<String, String> {
    let Some(aids) = node.inject_response.as_ref() else {
        return Ok(String::new());
    };

    let frontend_agents: HashSet<&str> = all_nodes
        .iter()
        .filter(|n| n.publishes_to_chat())
        .filter_map(|n| n.agent.as_deref().map(str::trim))
        .filter(|a| !a.is_empty())
        .collect();
    let required: HashSet<&str> = node
        .inject_response_required
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect();

    let mut reports = String::new();
    let mut missing_required: Vec<String> = Vec::new();
    for agent_id in aids {
        if frontend_agents.contains(agent_id.trim()) {
            // Контракт `inject_response` (валидация графа, 27.11.2026): сюда
            // попадают только бэкенд-отчёты. Если сюда всё же попал frontend-агент
            // (граф обошёл валидацию — стенд замеров, ручной вызов), это ошибка
            // конфигурации: НЕ пропускаем молча, а громко логируем и инжектим как
            // обычно — поведение явное, история не маскируется.
            log::error!(
                "[inject_response] '{}' — фронтенд-агент (output_type: frontend) в списке \
                 инжекта (узел '{}'): контракт нарушен, граф обязан ловиться валидацией \
                 (INJECT_RESPONSE_FRONTEND_AGENT). Инжект выполнен как есть",
                agent_id.trim(),
                node.id
            );
        }
        if reports.is_empty() {
            reports.push_str("### [ОТВЕТЫ КОЛЛЕГ]\n");
        }
        // Один SSOT сопоставления: канон `agent.id` + сырая ссылка YAML.
        // Точное равенство строк здесь было багом: сигнал валидатора писался
        // каноном, а ссылка `inject_response` — локальной формой.
        let key = AuthorKey::new(agents, team, agent_id);
        let report = messages
            .iter()
            .rev()
            .find(|m| key.matches(m.author.as_deref()) && m.msg_type == "signal")
            .map(|m| m.content.clone())
            .or_else(|| {
                messages
                    .iter()
                    .rev()
                    .find(|m| {
                        key.matches(m.author.as_deref())
                            && message_phase(m) != Some(1)
                            && (m.msg_type == "message" || m.msg_type == "thought")
                    })
                    .map(|m| m.content.clone())
            });
        match report {
            Some(report) => {
                reports.push_str(&format!("--- Ответ от {} ---\n{}\n\n", agent_id, report));
            }
            None if required.contains(agent_id.trim()) => {
                missing_required.push(agent_id.trim().to_string());
            }
            None => {
                reports.push_str(&format!("--- Ответ от {} ---\n[Ответ не найден]\n\n", agent_id));
            }
        }
    }

    if !missing_required.is_empty() {
        return Err(format!(
            "узел '{}': не найдены ОБЯЗАТЕЛЬНЫЕ отчёты коллег: {}. Граф объявил их в \
             `inject_response_required` — узел не выполняется, чтобы не работать вслепую. \
             Проверьте, что ноды-производители выполнены на этом пути (или перенесите ссылку \
             в `inject_response`, если отчёт — необязательный контекст)",
            node.id,
            missing_required.join(", ")
        ));
    }

    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::workflow_engine::parser::NodeDef;

    fn message(author: &str, msg_type: &str, phase: u8, content: &str) -> ChatMessage {
        ChatMessage {
            id: Some(format!("msg_{}", msg_type)),
            msg_type: msg_type.to_string(),
            content: content.to_string(),
            sub_calls: None,
            author: Some(author.to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: Some(phase),
            author_name: None,
        }
    }

    fn worker(inject_response: Option<Vec<String>>) -> NodeDef {
        NodeDef {
            inject_response,
            ..NodeDef::default()
        }
    }

    fn required_worker(
        inject_response: Option<Vec<String>>,
        inject_response_required: Option<Vec<String>>,
    ) -> NodeDef {
        NodeDef {
            inject_response,
            inject_response_required,
            ..NodeDef::default()
        }
    }

    /// Профиль агента для матчера: полный канон-путь, остальные поля пустые.
    fn agent(id: &str) -> crate::domain::agent_manager::AgentProfile {
        crate::domain::agent_manager::AgentProfile {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            system_prompt: String::new(),
            mode: "agent".to_string(),
            mcp_servers: Vec::new(),
            subagents: Vec::new(),
            folder: None,
            tools: Vec::new(),
            current_date: false,
            temperature: None,
            vision: false,
            think_budget_chars: None,
            disable_reasoning: false,
            require_tool_call: false,
            visible: true,
        }
    }

    /// Нода графа для гварда: id, агент и тип вывода.
    fn graph_node(id: &str, agent: &str, output_type: Option<&str>) -> NodeDef {
        NodeDef {
            id: id.to_string(),
            agent: Some(agent.to_string()),
            output_type: output_type.map(ToOwned::to_owned),
            ..NodeDef::default()
        }
    }

    #[test]
    fn response_injection_prefers_signal_over_text() {
        let node = worker(Some(vec!["validator_surface".to_string()]));
        // Порядок сообщений: signal ПОСЛЕ thought — signal должен выиграть.
        let messages = vec![
            message("validator_surface", "thought", 2, "текстовый разбор элемента"),
            message(
                "validator_surface",
                "signal",
                2,
                r#"{"validator_surface": {"e1": true}}"#,
            ),
        ];
        let reports = build_injected_reports(&node, &messages, &[], &[], None)
            .expect("инжект собирается");
        assert!(reports.contains("### [ОТВЕТЫ КОЛЛЕГ]"), "{}", reports);
        assert!(reports.contains("validator_surface"), "{}", reports);
        assert!(reports.contains("e1"), "в инжект попал не сигнал: {}", reports);
        assert!(
            !reports.contains("текстовый разбор"),
            "текстовый ответ предпочтён сигналу: {}",
            reports
        );
    }

    #[test]
    fn missing_report_is_declared_not_skipped() {
        let node = worker(Some(vec!["validator_facade".to_string()]));
        let reports = build_injected_reports(&node, &[], &[], &[], None)
            .expect("инжект собирается");
        assert!(
            reports.contains("[Ответ не найден]"),
            "пропуск слоя должен быть виден модели, а не молчать: {}",
            reports
        );
    }

    #[test]
    fn no_injection_yields_empty_block() {
        let node = worker(None);
        assert!(
            build_injected_reports(&node, &[], &[], &[], None)
                .expect("инжект собирается")
                .is_empty()
        );
    }

    /// Нарушение контракта, дошедшее до рантайма (граф обошёл валидацию),
    /// НЕ маскируется: frontend-ответ инжектится как объявлено в графе, а
    /// нарушение называется громко (`log::error!`). Тихий пропуск запрещён —
    /// именно он позволял конфигу врать о реальной топологии.
    #[test]
    fn runtime_contract_violation_injects_as_declared_not_silently_cut() {
        let node = worker(Some(vec!["synth".to_string(), "validator".to_string()]));
        let graph = vec![
            graph_node("call_synth", "synth", Some("frontend")),
            graph_node("call_validator", "validator", Some("backend")),
        ];
        let messages = vec![
            message("synth", "message", 2, "ответ синтезатора в чат"),
            message("validator", "thought", 2, "вердикт валидатора"),
        ];
        let reports = build_injected_reports(&node, &messages, &graph, &[], None)
            .expect("инжект собирается");
        assert!(reports.contains("### [ОТВЕТЫ КОЛЛЕГ]"), "{}", reports);
        assert!(
            reports.contains("вердикт валидатора"),
            "бэкенд-отчёт обязан инжектиться: {}",
            reports
        );
        assert!(
            reports.contains("ответ синтезатора"),
            "нарушение контракта не вырезается молча — инжект как объявлено: {}",
            reports
        );
    }

    /// Неразрешённое имя (нет ни одной ноды с таким агентом — стенды замеров,
    /// внешние авторы) гвард не режет: инжект работает как раньше.
    #[test]
    fn unresolved_agent_is_not_cut() {
        let node = worker(Some(vec!["external_author".to_string()]));
        let messages = vec![message("external_author", "message", 2, "внешний отчёт")];
        let reports = build_injected_reports(&node, &messages, &[], &[], None)
            .expect("инжект собирается");
        assert!(
            reports.contains("внешний отчёт"),
            "неразрешённый агент не обязан резаться: {}",
            reports
        );
    }

    /// РЕГРЕСС-ТЕСТ бага `1796038051078`: сигнал записан КАНОНОМ
    /// (`psychotherapist/backend/validator`), а `inject_response` ссылается
    /// локальной формой (`backend/validator`). Матчер обязан найти отчёт:
    /// раньше сравнение точным равенством давало `[Ответ не найден]`, и
    /// shadow_worker работал вслепую без e1..e9.
    #[test]
    fn canonical_signal_author_is_found_by_local_inject_ref() {
        let node = required_worker(
            Some(vec!["backend/validator".to_string()]),
            Some(vec!["backend/validator".to_string()]),
        );
        let agents = vec![agent("psychotherapist/backend/validator")];
        let messages = vec![message(
            "psychotherapist/backend/validator",
            "signal",
            2,
            r#"{"e1": true, "e3": false}"#,
        )];
        let reports =
            build_injected_reports(&node, &messages, &[], &agents, Some("psychotherapist"))
                .expect("канон обязан находиться локальной ссылкой");
        assert!(reports.contains("e1"), "сигнал не дошёл до инжекта: {}", reports);
        assert!(
            !reports.contains("[Ответ не найден]"),
            "обязательный отчёт не найден: {}",
            reports
        );
    }

    /// Legacy-совместимость: сессии до фикса хранят `author` сырой ссылкой
    /// (`backend/decomposer`) — ссылка `inject_response` обязана её находить.
    #[test]
    fn legacy_raw_author_is_still_found() {
        let node = worker(Some(vec!["backend/decomposer".to_string()]));
        let agents = vec![agent("psychotherapist/backend/decomposer")];
        let messages = vec![message("backend/decomposer", "thought", 2, "декомпозиция мишеней")];
        let reports = build_injected_reports(
            &node,
            &messages,
            &[],
            &agents,
            Some("psychotherapist"),
        )
        .expect("legacy-сессия обязана читаться");
        assert!(
            reports.contains("декомпозиция мишеней"),
            "legacy-автор не найден: {}",
            reports
        );
    }

    /// Fail-closed: обязательный отчёт отсутствует → узел НЕ выполняется.
    /// «Работать вслепую» — не состояние рантайма (иначе пайплайн молча тупеет).
    #[test]
    fn missing_required_report_fails_closed() {
        let node = required_worker(
            Some(vec!["backend/validator".to_string(), "backend/decomposer".to_string()]),
            Some(vec!["backend/validator".to_string()]),
        );
        let agents = vec![
            agent("psychotherapist/backend/validator"),
            agent("psychotherapist/backend/decomposer"),
        ];
        let messages = vec![message("backend/decomposer", "thought", 2, "декомпозиция есть")];
        let err = build_injected_reports(
            &node,
            &messages,
            &[],
            &agents,
            Some("psychotherapist"),
        )
        .expect_err("обязательный отчёт отсутствует — узел обязан упасть");
        assert!(
            err.contains("backend/validator") && err.contains("inject_response_required"),
            "ошибка обязана называть причину и поле: {}",
            err
        );
        assert!(
            !err.contains("backend/decomposer"),
            "необязательный отчёт не должен попасть в ошибку: {}",
            err
        );
    }
}