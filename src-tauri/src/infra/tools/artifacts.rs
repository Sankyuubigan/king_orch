//! 📦 Реестр артефактов сессии — платформо-нейтральный SSOT (C3, PRP 261128_0153).
//!
//! Перенесён из media.rs: реестр — не media-специфика, а сессионный реестр
//! результатов тулов (path + tool_name), на который ссылаются мобильные
//! потребители (excel/orchestrator/workflow_engine). На Android media-тула нет
//! (desktop-only, C3), но `ToolCtx.image_artifacts` обязан существовать — тип
//! обязан жить вне desktop-модуля. `resolve_any` — кросс-тул ЧТЕНИЕ источника
//! («edit_image → generate_mesh»); `resolve` — строгий attach-путь: тип
//! артефакта обязан совпадать с тулом.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub struct ImageArtifactRegistry {
    next_id: AtomicU64,
    paths: Mutex<HashMap<String, (String, String)>>,
}

impl ImageArtifactRegistry {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            paths: Mutex::new(HashMap::new()),
        }
    }

    pub fn register(&self, path: String, tool_name: &str) -> Result<String, String> {
        let id = format!("artifact_{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut paths = self
            .paths
            .lock()
            .map_err(|_| "Реестр media-артефактов заблокирован".to_string())?;
        paths.insert(id.clone(), (path, tool_name.to_string()));
        Ok(id)
    }

    pub fn resolve(&self, id: &str, tool_name: &str) -> Result<String, String> {
        let entry = self
            .paths
            .lock()
            .map_err(|_| "Реестр media-артефактов заблокирован".to_string())?
            .get(id)
            .cloned();
        let Some((path, registered_tool)) = entry else {
            log::error!("Неизвестный media-артефакт: {}", id);
            return Err("Неизвестный media-артефакт".to_string());
        };
        if registered_tool != tool_name {
            log::error!(
                "Инструмент '{}' попытался приложить артефакт другого типа '{}'",
                tool_name,
                id
            );
            return Err("Артефакт создан другим инструментом".to_string());
        }
        Ok(path)
    }

    /// Путь артефакта БЕЗ проверки tool_name — кросс-тул ЧТЕНИЕ источника
    /// (сценарий «edit_image → generate_mesh по правленной картинке» в одном
    /// ходе). Attach-путь (`resolve`) по-прежнему строг.
    pub fn resolve_any(&self, id: &str) -> Result<String, String> {
        let entry = self
            .paths
            .lock()
            .map_err(|_| "Реестр media-артефактов заблокирован".to_string())?
            .get(id)
            .cloned();
        match entry {
            Some((path, _)) => Ok(path),
            None => Err(format!("Неизвестный артефакт сессии: {}", id)),
        }
    }

    /// Есть ли в реестре артефакт с таким путём (сравнение нормализованное:
    /// сепаратор и регистр не значимы)? Гейт источника ffmpeg-тулов — сценарий
    /// «почини свой же клип»: результат предыдущего ffmpeg_run в том же ходе
    /// читается без повторного прикрепления.
    pub fn contains_path(&self, path: &str) -> bool {
        let needle = path.replace('/', "\\").to_ascii_lowercase();
        self.paths
            .lock()
            .map(|g| {
                g.values()
                    .any(|(p, _)| p.replace('/', "\\").to_ascii_lowercase() == needle)
            })
            .unwrap_or(false)
    }
}
