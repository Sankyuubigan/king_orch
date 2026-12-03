//! SSOT сопоставления автора сообщения со ссылкой графа (`inject_response`,
//! `required`, system_condition-действия).
//!
//! # Зачем
//!
//! `ChatMessage.author` — машина-ключ. До 01.12.2026 один и тот же агент
//! попадал в историю в ДВУХ формах: оркестратор писал канонический `agent.id`
//! (`psychotherapist/backend/validator`), workflow-движок — сырую ссылку YAML
//! (`backend/validator`). Потребители сравнивали строки точным равенством, и
//! сигнал валидатора не находился ссылкой `inject_response: [backend/validator]`
//! (сессия `1796038051078`: `[Ответ не найден]`, shadow_worker работал вслепую).
//!
//! Теперь пишущая сторона использует один ключ
//! ([`crate::domain::agent_manager::resolve_author_key`]), а сравнение — только
//! через этот матчер. Он принимает **канон** (новые записи) и **сырую ссылку**
//! (сессии, записанные до фикса, и стенды без каталога агентов): старые данные
//! читаются без регрессии, класс «канон ≠ локальная ссылка» закрыт.

use crate::domain::agent_manager::{resolve_author_key, AgentProfile};

/// Ключ автора для одной ссылки графа: канон (если ссылка разрешилась) плюс
/// сама ссылка для совместимости со старыми сессиями.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorKey {
    canonical: Option<String>,
    raw: String,
}

impl AuthorKey {
    /// `agents`/`team` — каталог агентов и команда графа: та же пара, которой
    /// резолвится нода (`resolve_agent_in_workflow`), поэтому автор и узел не
    /// могут разойтись в трактовке ссылки.
    pub fn new(agents: &[AgentProfile], team: Option<&str>, reference: &str) -> Self {
        let raw = reference.trim().to_string();
        let canonical = resolve_author_key(agents, team, &raw).map(str::to_string);
        Self { canonical, raw }
    }

    /// Сообщение принадлежит этому ключу (канон ЛИБО сырая ссылка).
    pub fn matches(&self, author: Option<&str>) -> bool {
        let Some(author) = author else {
            return false;
        };
        author == self.raw.as_str() || self.canonical.as_deref() == Some(author)
    }

    /// Ключ для ЗАПИСИ в `ChatMessage.author`: канон, если ссылка разрешилась,
    /// иначе сырая ссылка (стенд без каталога — поведение как до 27.11.2026).
    pub fn write_key(&self) -> &str {
        self.canonical.as_deref().unwrap_or(self.raw.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str) -> AgentProfile {
        AgentProfile {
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

    #[test]
    fn local_reference_matches_canonical_author() {
        // Точная форма бага: ссылка YAML локальна, автор — канон.
        let agents = vec![agent("psychotherapist/backend/validator")];
        let key = AuthorKey::new(&agents, Some("psychotherapist"), "backend/validator");
        assert_eq!(key.write_key(), "psychotherapist/backend/validator");
        assert!(key.matches(Some("psychotherapist/backend/validator")));
        assert!(key.matches(Some("backend/validator")), "legacy-сессии обязаны читаться");
        assert!(!key.matches(Some("psychotherapist/backend/decomposer")));
        assert!(!key.matches(None));
    }

    #[test]
    fn global_reference_matches_itself_and_raw() {
        let agents = vec![agent("research/backend/web_researcher")];
        let key = AuthorKey::new(&agents, Some("coder"), "research/backend/web_researcher");
        assert_eq!(key.write_key(), "research/backend/web_researcher");
        assert!(key.matches(Some("research/backend/web_researcher")));
    }

    #[test]
    fn unresolved_reference_writes_raw_and_matches_raw() {
        // Стенд без каталога агентов: поведение как до фикса, ничего не ломаем.
        let key = AuthorKey::new(&[], None, "external_author");
        assert_eq!(key.write_key(), "external_author");
        assert!(key.matches(Some("external_author")));
        assert!(!key.matches(Some("other")));
    }
}
