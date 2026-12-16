//! Резолв id → вложения (короткие алиасы + легаси hex).
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026), поведение не менялось;
//! путь `super::image_ids` заменён на `image_ids` (импорт из orchestrator — модуль на
//! уровень глубже, цепочки `super::super` не используем).

use super::*;
use crate::domain::orchestrator::image_ids;
use crate::infra::{ChatAttachment, ChatMessage};
use std::collections::HashSet;

impl RequestMedia {
    pub fn resolve_arguments(
        &self,
        arguments: &serde_json::Value,
        messages: &[ChatMessage],
    ) -> Result<Vec<ChatAttachment>, String> {
        let source_image_ids = arguments
            .get("source_image_ids")
            .ok_or_else(|| "source_image_ids обязателен".to_string())?
            .as_array()
            .ok_or_else(|| "source_image_ids должен быть массивом строк".to_string())?;
        let source_image_ids = source_image_ids
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "source_image_ids должен содержать только строки".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.resolve(&source_image_ids, messages)
    }

    /// Резолв аудио-вложений для voice-фн (Этап 3). `source_audio_ids`
    /// ОПЦИОНАЛЕН: нет / [] → Ok(vec![]) — обязательность пары решает тул
    /// по своей семантике (create — опционально; edit с voice_desc без
    /// голоса — честный Usage на своей стороне).
    pub fn resolve_audio_arguments(
        &self,
        arguments: &serde_json::Value,
        messages: &[ChatMessage],
    ) -> Result<Vec<ChatAttachment>, String> {
        let Some(source_audio_ids) = arguments.get("source_audio_ids") else {
            return Ok(Vec::new());
        };
        let source_audio_ids = source_audio_ids
            .as_array()
            .ok_or_else(|| "source_audio_ids должен быть массивом строк".to_string())?;
        let source_audio_ids = source_audio_ids
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "source_audio_ids должен содержать только строки".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.resolve_audio(&source_audio_ids, messages)
    }

    pub fn resolve(
        &self,
        source_image_ids: &[String],
        messages: &[ChatMessage],
    ) -> Result<Vec<ChatAttachment>, String> {
        if source_image_ids.is_empty() {
            return Err(format!(
                "source_image_ids пуст. Выбери ID из списка доступных изображений: {}",
                self.valid_ids()
            ));
        }
        self.resolve_from(&self.candidates, &self.request_attachments, source_image_ids, messages)
    }

    /// Аудио-версия `resolve` (backing store — audio_request_attachments,
    /// каталог — audio_candidates; допустимость пустого списка решает
    /// resolve_audio_arguments).
    pub fn resolve_audio(
        &self,
        source_audio_ids: &[String],
        messages: &[ChatMessage],
    ) -> Result<Vec<ChatAttachment>, String> {
        if source_audio_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.resolve_from(
            &self.audio_candidates,
            &self.audio_request_attachments,
            source_audio_ids,
            messages,
        )
    }

    /// Общий ресолв id → вложения (медиа-агностичен). Двухфазный поиск
    /// (F1, 29.10.26): сцена 1 — алиасы (модель видит только их), сцена 2 —
    /// легаси hex-id из старой схемы чата.
    fn resolve_from(
        &self,
        candidates: &[ImageCandidate],
        backing: &[ChatAttachment],
        source_ids: &[String],
        messages: &[ChatMessage],
    ) -> Result<Vec<ChatAttachment>, String> {
        let valid = if candidates.is_empty() {
            "(нет доступных)".to_string()
        } else {
            candidates
                .iter()
                .map(|candidate| candidate.alias.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut seen = HashSet::new();
        let mut resolved = Vec::with_capacity(source_ids.len());
        for source_id in source_ids {
            if !seen.insert(source_id.clone()) {
                continue;
            }
            // Фазы раздельные НАРОЧНО: алиасы короткие («hist01»), а
            // fuzz-восстановление по hex-списку не должно иметь шанса
            // сматчить короткую форму (insertion-дистанция до 16-символьного
            // hex — заведомо > 2). Ошибки показывают только алиасы.
            let alias_ids: Vec<&str> = candidates
                .iter()
                .map(|candidate| candidate.alias.as_str())
                .collect();
            let real_ids: Vec<&str> = candidates
                .iter()
                .map(|candidate| candidate.id.as_str())
                .collect();
            let lookup = image_ids::lookup_id(source_id, &alias_ids);
            let lookup = if matches!(lookup, image_ids::IdLookup::NotFound { .. }) {
                image_ids::lookup_id(source_id, &real_ids)
            } else {
                lookup
            };
            let matched_id = image_ids::finalize_lookup(lookup, source_id, &valid)?;
            let candidate = candidates
                .iter()
                .find(|candidate| candidate.alias == matched_id || candidate.id == matched_id)
                .ok_or_else(|| {
                    format!(
                        "Вложение '{}' исчезло из каталога между стадиями ресолва",
                        matched_id
                    )
                })?;
            resolved.push(Self::resolve_candidate_from(backing, candidate, messages)?);
        }
        Ok(resolved)
    }

    fn resolve_candidate_from(
        backing: &[ChatAttachment],
        candidate: &ImageCandidate,
        messages: &[ChatMessage],
    ) -> Result<ChatAttachment, String> {
        match &candidate.locator {
            ImageLocator::Request(index) => backing
                .get(*index)
                .cloned()
                .ok_or_else(|| format!("Вложение '{}' отсутствует в текущем запросе", candidate.id)),
            ImageLocator::Message {
                message_id,
                message_index,
                attachment_index,
            } => {
                let message = messages
                    .get(*message_index)
                    .filter(|m| m.id.as_deref() == Some(message_id.as_str()))
                    .or_else(|| {
                        messages
                            .iter()
                            .find(|m| m.id.as_deref() == Some(message_id.as_str()))
                    })
                    .ok_or_else(|| {
                        format!("Сообщение '{}' для изображения '{}' отсутствует в сессии", message_id, candidate.id)
                    })?;
                message
                    .attachments
                    .as_ref()
                    .and_then(|attachments| attachments.get(*attachment_index))
                    .cloned()
                    .ok_or_else(|| {
                        format!(
                            "Вложение '{}' сообщения '{}' отсутствует",
                            candidate.id, message_id
                        )
                    })
            }
        }
    }

    fn valid_ids(&self) -> String {
        if self.candidates.is_empty() {
            return "(нет доступных изображений)".to_string();
        }
        self.candidates
            .iter()
            .map(|candidate| candidate.alias.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}
