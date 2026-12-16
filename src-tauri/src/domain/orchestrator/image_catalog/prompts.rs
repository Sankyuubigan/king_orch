//! Тексты каталогов меди-промпта (image/video/refmod/excel/json/mesh/audio).
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::*;

impl RequestMedia {
    /// Строки перечисления кандидатов — общие для image-, audio- и video-каталога.
    fn candidate_rows(&self) -> String {
        Self::rows_of(&self.candidates)
    }

    fn rows_of(candidates: &[ImageCandidate]) -> String {
        let mut out = String::new();
        for candidate in candidates {
            let origin = match candidate.origin {
                ImageOrigin::CurrentRequest => "текущий запрос",
                ImageOrigin::History => "история чата",
            };
            out.push_str(&format!(
                "- id=\"{}\"; origin={}; message_id={}; author={}; file=\"{}\"; mime={}; context=\"{}\"\n",
                candidate.alias,
                origin,
                candidate.message_id,
                candidate.author,
                safe_file_name(&candidate.file_name),
                candidate.mime_type,
                candidate.context
            ));
        }
        out
    }

    pub fn candidate_prompt(&self) -> String {
        if self.candidates.is_empty() {
            return String::new();
        }
        let mut out = String::from("[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]\n");
        out.push_str(&self.candidate_rows());
        out.push_str(
            "Выбирай только существующие id. Порядок source_image_ids = роли картинок: \
             первый id — холст (<image1>, его композиция/поза/фон сохраняются), дальше — \
             источники материала (<image2>, ...). В промпте адресуй картинки тегами \
             <image1>, <image2>.",
        );
        out
    }

    /// Каталог для видео-агента (`{{ video_image_candidates }}`): порядок
    /// «холст → материалы» из image-редактора тут не действует — у видео явная
    /// роль картинок (первый кадр vs референсы 1–3, см. тул-схему
    /// generate_video / video_maker.md).
    pub fn video_candidate_prompt(&self) -> String {
        if self.candidates.is_empty() {
            return String::new();
        }
        let mut out = String::from("[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]\n");
        out.push_str(&self.candidate_rows());
        out.push_str(
            "Выбирай только существующие id. РОВНО ОДИН id в `source_image_ids` = картинка-ПЕРВЫЙ КАДР (аргумент image_usage:\"first_frame\"). 1–3 id = РЕФЕРЕНСЫ сцены/персонажа — движок возьмёт их как образцы (image_usage:\"reference\"). Правила выбора роли — в правилах твоего агента.",
        );
        out
    }

    /// Каталог для refmod-агента (`{{ refmod_image_candidates }}`): те же строки
    /// кандидатов, футер — мягкая рекомендация расстановки кадров (первым —
    /// крупный план лица): порядок source_image_ids = порядок кадров карточки.
    /// Чужой футер (холст/первый кадр) здесь эпистемически неверен — модель
    /// расставила бы кадры не так.
    pub fn refmod_candidate_prompt(&self) -> String {
        if self.candidates.is_empty() {
            return String::new();
        }
        let mut out = String::from("[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]\n");
        out.push_str(&self.candidate_rows());
        out.push_str(
            "Выбирай только существующие id. Порядок source_image_ids = порядок кадров карточки \
             (1-й id станет Picture 1 для движка видео). Рекомендуется первым передавать самый \
             чёткий крупный план лица без перекрытий, дальше — другие ракурсы (до 8). Все фото — \
             ОДИН И ТОТ ЖЕ человек. Габариты фото любые — нормализация при сохранении \
             автоматическая.",
        );
        out
    }

    /// Каталог таблиц для Excel-агента (`{{ spreadsheet_files }}`): вложения
    /// .xlsx/.csv/.tsv (+ честная пометка для не поддерживаемых .xls/.xlsm —
    /// молча терять файл юзера запрещено). Источник путей — attachment_refs
    /// (политика видимости 28.10.2026: пути видны модели; excel-тулы гейтят
    /// их allow-read списком `current_attachment_paths()`).
    pub fn spreadsheet_files_prompt(&self) -> String {
        let table_exts = ["xlsx", "csv", "tsv"];
        let rejected_exts = ["xls", "xlsm", "ods"];
        let mut rows = String::new();
        let mut rejected = String::new();
        for r in &self.attachment_refs {
            let name = r.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
            let ext = name
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let origin = match r.get("origin").and_then(|v| v.as_str()) {
                Some("current") => "текущий запрос",
                _ => "история чата",
            };
            let path = r.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            if table_exts.contains(&ext.as_str()) {
                rows.push_str(&format!("- file=\"{}\"; path={}; origin={}\n", name, path, origin));
            } else if rejected_exts.contains(&ext.as_str()) {
                rejected.push_str(&format!("- file=\"{}\" (origin={})\n", name, origin));
            }
        }
        if rows.is_empty() && rejected.is_empty() {
            return String::new();
        }
        let mut out = String::from("[ТАБЛИЦЫ ЗАПРОСА]\n");
        if !rows.is_empty() {
            out.push_str(&rows);
            out.push_str(
                "Передавай path из этого списка в аргумент `path` excel-тулов. Файлы истории \
                 тоже доступны: юзер уже отдавал их в чат.\n",
            );
        }
        if !rejected.is_empty() {
            out.push_str(&format!(
                "[НЕ ПОДДЕРЖИВАЮТСЯ] старые форматы (честно скажи пользователю, что нужен .xlsx):\n{}",
                rejected
            ));
        }
        out
    }

    /// Каталог JSON-вложений (`{{ json_files }}`): прикреплённые .json
    /// (текущий запрос + история) как JSON-массив {file_name, file_path,
    /// origin} — источник для тулов-импортёров графа (напр. кейс
    /// психотерапевта). Директории и вложения без пути на диске исключаются —
    /// прочитать их файл тулом невозможно. Формат — JSON, а не текст-каталог:
    /// args ноды уходят тулу одним argv-токеном, и тул разбирает их
    /// JSON.parse'ом, а не парсингом форматированных строк.
    pub fn json_files_catalog(&self) -> String {
        let refs: Vec<serde_json::Value> = self
            .attachment_refs
            .iter()
            .filter(|r| {
                let name = r.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
                let path = r.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
                let is_dir = r.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
                !is_dir
                    && !path.is_empty()
                    && name
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .eq_ignore_ascii_case("json")
            })
            .map(|r| {
                serde_json::json!({
                    "file_name": r.get("file_name").and_then(|v| v.as_str()).unwrap_or(""),
                    "file_path": r.get("file_path").and_then(|v| v.as_str()).unwrap_or(""),
                    "origin": r.get("origin").and_then(|v| v.as_str()).unwrap_or(""),
                })
            })
            .collect();
        if refs.is_empty() {
            return String::new();
        }
        serde_json::to_string(&refs).unwrap_or_default()
    }

    /// Каталог видео для ffmpeg-агента (`{{ video_files }}`): вложения-
    /// контейнеры текущего запроса и истории с абсолютными путями —
    /// источники ffmpeg_probe/ffmpeg_run (гейт allow-read тот же, что у
    /// excel-тулов: `current_attachment_paths()`).
    pub fn video_files_prompt(&self) -> String {
        let video_exts = [
            "mp4", "mkv", "mov", "m4v", "ts", "flv", "wmv", "avi", "webm", "mpg", "mpeg", "3gp",
            "ogv",
        ];
        let mut rows = String::new();
        for r in &self.attachment_refs {
            let name = r.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
            let ext = name
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if !video_exts.contains(&ext.as_str()) {
                continue;
            }
            let origin = match r.get("origin").and_then(|v| v.as_str()) {
                Some("current") => "текущий запрос",
                _ => "история чата",
            };
            let path = r.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            rows.push_str(&format!("- file=\"{}\"; path={}; origin={}\n", name, path, origin));
        }
        if rows.is_empty() {
            return String::new();
        }
        let mut out = String::from("[ВИДЕО ЗАПРОСА]\n");
        out.push_str(&rows);
        out.push_str(
            "Передавай path из этого списка в аргумент `path` ffmpeg_probe/ffmpeg_run. \
             Файлы истории тоже доступны: юзер уже отдавал их в чат. Сначала вызови \
             ffmpeg_probe, чтобы знать длительность и дорожки.\n",
        );
        out
    }

    /// Каталог GLB-моделей для rig-агента (`{{ mesh_files }}`): вложения .glb
    /// текущего запроса и истории с абсолютными путями — источник rig_mesh
    /// (гейт allow-read тот же, что у excel/ffmpeg: `current_attachment_paths()`).
    /// GLB из результатов generate_mesh/rig_mesh идут отдельно — как
    /// artifact_N через реестр артефактов (id в маркере результата тула).
    pub fn mesh_files_prompt(&self) -> String {
        let mut rows = String::new();
        for r in &self.attachment_refs {
            let name = r.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
            if !name.to_ascii_lowercase().ends_with(".glb") {
                continue;
            }
            let origin = match r.get("origin").and_then(|v| v.as_str()) {
                Some("current") => "текущий запрос",
                _ => "история чата",
            };
            let path = r.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            rows.push_str(&format!("- file=\"{}\"; path={}; origin={}\n", name, path, origin));
        }
        if rows.is_empty() {
            return String::new();
        }
        let mut out = String::from("[GLB ЧАТА]\n");
        out.push_str(&rows);
        out.push_str(
            "Передавай path из этого списка в аргумент `source_mesh_ids` тула rig_mesh \
             (или id artifact_N из результата generate_mesh/rig_mesh). РОВНО один \
             источник на вызов.\n",
        );
        out
    }

    /// Каталог аудио для voice-фн refmod-тулов (`{{ audio_candidates }}`,
    /// Этап 3): сэмплы голоса, прикладываемые к refmod_create/refmod_edit.
    pub fn audio_candidates_prompt(&self) -> String {
        if self.audio_candidates.is_empty() {
            return String::new();
        }
        let mut out = String::from("[ДОСТУПНЫЕ АУДИО-САМПЛЫ]\n");
        out.push_str(&Self::rows_of(&self.audio_candidates));
        out.push_str(
            "Выбирай только существующие id. id уходят в `source_audio_ids` refmod-тулов \
             (сэмпл голоса персонажа карточки). mp3/wav/m4a/ogg-vorbis/flac поддержаны; \
             записи webm/opus движок не декодирует — честно попроси mp3 или wav.",
        );
        out
    }

    pub fn message_suffix(&self, message_id: Option<&str>) -> String {
        let Some(message_id) = message_id else {
            return String::new();
        };
        let ids = self
            .candidates
            .iter()
            .filter(|candidate| candidate.message_id == message_id)
            .map(|candidate| format!("\"{}\"", candidate.alias))
            .collect::<Vec<_>>();
        if ids.is_empty() {
            String::new()
        } else {
            format!("\n[Изображения этого сообщения: {}]", ids.join(", "))
        }
    }
}

fn safe_file_name(file_name: &str) -> &str {
    file_name
        .rsplit(|character| character == '/' || character == '\\')
        .next()
        .unwrap_or(file_name)
}
