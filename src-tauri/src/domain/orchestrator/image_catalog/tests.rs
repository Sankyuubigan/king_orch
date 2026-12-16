//! Тесты каталога медиа-вложений: общие хелперы и группы тестов.
//!
//! Перенесены из `image_catalog.rs` (декомпозиция 17.12.2026); имена, содержимое
//! и атрибуты тестов не менялись — изменились только файлы-носители.

use super::*;
use crate::infra::{ChatAttachment, ChatMessage};

mod audio;
mod bundle;
mod file_catalogs;
mod media_catalog;

    fn attachment(name: &str, data: &str) -> ChatAttachment {
        ChatAttachment {
            file_name: name.to_string(),
            mime_type: "image/png".to_string(),
            data_base64: data.to_string(),
            file_path: None,
            is_dir: Some(false),
        }
    }

    fn message(id: &str, author: &str, content: &str, images: Vec<ChatAttachment>) -> ChatMessage {
        ChatMessage {
            id: Some(id.to_string()),
            msg_type: "message".to_string(),
            content: content.to_string(),
            sub_calls: None,
            author: Some(author.to_string()),
            model: None,
            time_sec: None,
            attachments: Some(images),
            phase: Some(2),
            author_name: None,
        }
    }
