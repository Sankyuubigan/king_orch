//! Каталог медиа: `RequestMedia::empty/build` и аксессоры.
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::*;
use crate::infra::{ChatAttachment, ChatMessage};
use sha2::{Digest, Sha256};

impl RequestMedia {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn build(request_attachments: &[ChatAttachment], messages: &[ChatMessage]) -> Self {
        let current_user = messages
            .iter()
            .rev()
            .find(|m| m.author.as_deref() == Some("user"));
        let current_user_id = current_user
            .and_then(|m| m.id.as_deref())
            .unwrap_or("")
            .to_string();
        let current_user_context = current_user
            .map(|m| compact_context(&m.content))
            .unwrap_or_default();
        let has_current_images = request_attachments
            .iter()
            .any(|attachment| attachment.mime_type.starts_with("image/"));
        let has_current_audios = request_attachments
            .iter()
            .any(|attachment| attachment.mime_type.starts_with("audio/"));
        let mut candidates = Vec::new();
        let mut stored_request_attachments = Vec::new();
        let mut audio_candidates = Vec::new();
        let mut stored_audio_attachments = Vec::new();
        let mut attachment_refs = Vec::new();
        // Алиасы истории от старых к новым (порядок обхода messages). Две
        // цифры ровно: `hist_01`…`hist_25` — канонические виды алиасов не
        // содержатся друг в друге («hist01» ⊄ «hist02»), так что стадия
        // embedded-подстроки в lookup_id не порождает ложных матчей между
        // алиасами (у одноцифровой схемы `hist_1`/`hist_10` было бы).
        let mut history_sequence = 0usize;
        let mut audio_history_sequence = 0usize;

        for (index, attachment) in request_attachments.iter().enumerate() {
            attachment_refs.push(serde_json::json!({
                "file_name": attachment.file_name,
                "mime_type": attachment.mime_type,
                "file_path": attachment.file_path,
                "is_dir": attachment.is_dir.unwrap_or(false),
                "origin": "current",
            }));
            if attachment.mime_type.starts_with("audio/") {
                // Сэмпл голоса (Этап 3): алиас `aud_req_NN`, позиция в
                // audio_request_attachments = locator Request(index).
                audio_candidates.push(ImageCandidate {
                    id: format!("aud_req_{index}"),
                    alias: format!("aud_req_{index}"),
                    locator: ImageLocator::Request(stored_audio_attachments.len()),
                    origin: ImageOrigin::CurrentRequest,
                    message_id: current_user_id.clone(),
                    author: "user".to_string(),
                    file_name: attachment.file_name.clone(),
                    mime_type: attachment.mime_type.clone(),
                    context: current_user_context.clone(),
                });
                stored_audio_attachments.push(attachment.clone());
                continue;
            }
            if !attachment.mime_type.starts_with("image/") {
                continue;
            }
            let candidate = ImageCandidate {
                id: format!("req_{index}"),
                alias: format!("req_{index}"),
                locator: ImageLocator::Request(stored_request_attachments.len()),
                origin: ImageOrigin::CurrentRequest,
                message_id: current_user_id.clone(),
                author: "user".to_string(),
                file_name: attachment.file_name.clone(),
                mime_type: attachment.mime_type.clone(),
                context: current_user_context.clone(),
            };
            stored_request_attachments.push(attachment.clone());
            candidates.push(candidate);
        }

        for (message_index, message) in messages.iter().enumerate() {
            if message.msg_type == "thought" || message.msg_type == "signal" {
                continue;
            }
            let is_current_user_message =
                message.id.as_deref() == Some(current_user_id.as_str());
            if (has_current_images || has_current_audios) && is_current_user_message {
                continue;
            }
            let Some(attachments) = message.attachments.as_ref() else {
                continue;
            };
            let message_id = message
                .id
                .clone()
                .unwrap_or_else(|| format!("message_{message_index}"));
            for (attachment_index, attachment) in attachments.iter().enumerate() {
                // Ссылки на вложения истории — любого формата (текущий ход уже
                // учтён в request_attachments с origin "current").
                if !is_current_user_message {
                    attachment_refs.push(serde_json::json!({
                        "file_name": attachment.file_name,
                        "mime_type": attachment.mime_type,
                        "file_path": attachment.file_path,
                        "is_dir": attachment.is_dir.unwrap_or(false),
                        "origin": "history",
                    }));
                }
                if attachment.mime_type.starts_with("audio/") {
                    audio_history_sequence += 1;
                    audio_candidates.push(ImageCandidate {
                        id: history_image_id(&message_id, attachment_index, attachment),
                        alias: format!("aud_hist_{:02}", audio_history_sequence),
                        locator: ImageLocator::Message {
                            message_id: message_id.clone(),
                            message_index,
                            attachment_index,
                        },
                        origin: ImageOrigin::History,
                        message_id: message_id.clone(),
                        author: message.author.clone().unwrap_or_default(),
                        file_name: attachment.file_name.clone(),
                        mime_type: attachment.mime_type.clone(),
                        context: compact_context(&message.content),
                    });
                    continue;
                }
                if !attachment.mime_type.starts_with("image/") {
                    continue;
                }
                history_sequence += 1;
                candidates.push(ImageCandidate {
                    id: history_image_id(&message_id, attachment_index, attachment),
                    alias: format!("hist_{:02}", history_sequence),
                    locator: ImageLocator::Message {
                        message_id: message_id.clone(),
                        message_index,
                        attachment_index,
                    },
                    origin: ImageOrigin::History,
                    message_id: message_id.clone(),
                    author: message.author.clone().unwrap_or_default(),
                    file_name: attachment.file_name.clone(),
                    mime_type: attachment.mime_type.clone(),
                    context: compact_context(&message.content),
                });
            }
        }

        Self {
            request_attachments: stored_request_attachments,
            candidates,
            audio_request_attachments: stored_audio_attachments,
            audio_candidates,
            attachment_refs,
        }
    }

    pub fn current_attachments(&self) -> &[ChatAttachment] {
        &self.request_attachments
    }

    /// Все вложения (любого формата) текущего запроса и истории — структурные
    /// ссылки для графа и allow-read тулов.
    pub fn attachment_refs(&self) -> &[serde_json::Value] {
        &self.attachment_refs
    }

    /// Пути прикреплённых файлов (текущий запрос + история сессии) — список
    /// allow-read для Deno-тулов графа: юзер явно отдал эти файлы в чат
    /// (повторный вопрос без повторного прикрепления берёт .jhd из истории —
    /// он должен так же читаться тулом).
    pub fn current_attachment_paths(&self) -> Vec<String> {
        self.attachment_refs
            .iter()
            .filter_map(|r| {
                r.get("file_path")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .collect()
    }

    /// Строки `[Вложение: имя → путь]` текущего запроса — добавляются к тексту
    /// текущего хода ({{ user_message }} и user_message.output.text).
    pub fn current_attachment_lines(&self) -> String {
        let mut out = String::new();
        for r in &self.attachment_refs {
            if r.get("origin").and_then(|v| v.as_str()) != Some("current") {
                continue;
            }
            let name = r.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
            match r.get("file_path").and_then(|v| v.as_str()) {
                Some(path) => out.push_str(&format!("\n[Вложение: {} → {}]", name, path)),
                None => out.push_str(&format!("\n[Вложение: {}]", name)),
            }
        }
        out
    }

    /// Алиасы кандидатов — ЕДИНСТВЕННАЯ форма id, которую видит модель
    /// (промпт, suffix, списки допустимых). Сырой hex наружу не идёт;
    /// `resolve` принимает и его как легаси-путь.
    pub fn candidate_ids(&self) -> Vec<&str> {
        self.candidates
            .iter()
            .map(|candidate| candidate.alias.as_str())
            .collect()
    }
}

fn history_image_id(
    message_id: &str,
    attachment_index: usize,
    attachment: &ChatAttachment,
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        message_id,
        &attachment_index.to_string(),
        &attachment.file_name,
        &attachment.mime_type,
        attachment.file_path.as_deref().unwrap_or(&attachment.data_base64),
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = format!("{:x}", hasher.finalize());
    format!("hist_{}", &digest[..16])
}

fn compact_context(content: &str) -> String {
    // Пути в контексте видимы (политика 28.10.2026) — только усечение длины.
    content.chars().take(240).collect()
}
