use crate::domain::orchestrator::RequestMedia;
use crate::infra::{llm_history, ChatMessage};
use std::collections::HashMap;
use std::sync::Arc;

/// Контекст выполнения workflow — передаётся между узлами
#[derive(Debug, Clone)]
pub struct WorkflowContext {
    /// Оригинальный запрос пользователя
    pub user_message: String,
    /// Выводы всех узлов (id узла → JSON значение)
    pub node_outputs: HashMap<String, serde_json::Value>,
    /// Все сообщения сессии
    pub messages: Vec<ChatMessage>,
    /// История сообщений (только от пользователя и ассистента)
    pub history: Vec<ChatMessage>,
    /// Флаг: финальный узел workflow уже сохранил результат как message
    pub output_emitted: bool,
    /// Явный signal bus: ключ сигнала → JSON значение.
    /// Заполняется ТОЛЬКО из pending_signal вызывающего (нативный emit_signal,
    /// сигнал сабагента, текстовый fallback — nodes.rs:518 / dispatch.rs:887).
    /// При создании контекста ПУСТОЙ: сигналы прошлых ходов из messages[] сюда
    /// не гидрируются (это не SSOT-заявление про messages, а про доставку).
    /// SSOT для SignalRouter/ConditionRouter и {{ signals }} шаблона.
    pub signals: HashMap<String, serde_json::Value>,
    /// Группы нод, уже выполненные склеенным вызовом в ЭТОМ ходе.
    ///
    /// Инвариант фьюжинга: группа исполняется один раз за ход (`groups::fused_group_for`).
    /// Повторный вход в ту же группу идёт по её детерминированным нодам — сигналы
    /// уже лежат в `signals`, второй вызов LLM дал бы тот же результат за те же деньги.
    pub executed_groups: std::collections::HashSet<String>,
    /// Режим исполнения, выбранный пользователем В ЧАТЕ для этой сессии.
    ///
    /// Перекрывает `strategy:` файла графа, но только когда пользователь сделал
    /// явный выбор (тумблер в чате). `None` = «не переопределять»: файл главный,
    /// и UI не имеет права молча увести разговор в другой режим.
    pub strategy_override: Option<super::groups::ExecutionStrategy>,
    /// Лог последней смены режима — чтобы вкладка «Логи» показала, что режим
    /// взят из чата, а не из файла (§2.2: UI не должен молчать о подмене).
    pub strategy_source: &'static str,
    pub image_candidates: String,
    /// Каталог изображений для ВИДЕО-агентов (`{{ video_image_candidates }}`):
    /// футер с правилами ролей (первый кадр vs референс) вместо image-редакторного
    /// «холст → материалы». По образцу `{{ image_candidates }}`.
    pub video_image_candidates: String,
    /// Блок «Доступные LoRA» для видео-агентов (скан папки юзера + sidecar-
    /// описания). Заполняется при создании контекста (orchestrator), резолвится
    /// шаблоном `{{ video_loras }}` — по образцу `{{ image_candidates }}`.
    pub video_loras: String,
    /// Каталог RefMod-карточек для видео-агентов (`{{ video_refmods }}`):
    /// slug — имя — описание — число кадров (аргумент `refmod` тула
    /// generate_video). Заполняется при создании контекста, резолвится
    /// шаблоном — по образцу `{{ video_loras }}`.
    pub video_refmods: String,
    /// Каталог изображений для refmod-агентов (`{{ refmod_image_candidates }}`):
    /// футер — конвенция кадров карточки (лицо → ракурс → фигура), не ролей
    /// видео/холста. По образцу `{{ video_image_candidates }}`.
    pub refmod_image_candidates: String,
    /// Каталог аудио для voice-фн refmod-тулов (`{{ audio_candidates }}`,
    /// Этап 3): сэмплы голоса (mime audio/*) текущего запроса и истории.
    pub audio_candidates: String,
    /// То же для image-агентов (`{{ image_loras }}`): каталог image-лор на базе
    /// активного image-бандла. Без него модель выдумывает несуществующие стемы.
    pub image_loras: String,
    /// Каталог таблиц (`{{ spreadsheet_files }}`): вложения .xlsx/.csv/.tsv
    /// текущего запроса и истории с абсолютными путями — источники excel-тулов.
    /// Заполняется при создании контекста (orchestrator) из RequestMedia.
    pub spreadsheet_files: String,
    /// Каталог видео (`{{ video_files }}`): вложения-контейнеры текущего
    /// запроса и истории с абсолютными путями — источники ffmpeg-тулов.
    /// Заполняется при создании контекста (orchestrator) из RequestMedia.
    pub video_files: String,
    /// Каталог GLB-моделей (`{{ mesh_files }}`): вложения .glb текущего
    /// запроса и истории с абсолютными путями — источники rig-тула (гейт
    /// allow-read тот же, что у excel/ffmpeg: `current_attachment_paths()`).
    /// Заполняется при создании контекста (orchestrator) из RequestMedia.
    pub mesh_files: String,
    /// Каталог JSON-вложений (`{{ json_files }}`): прикреплённые .json
    /// (текущий запрос + история) как JSON-массив {file_name, file_path,
    /// origin} — источник тулов-импортёров графа (напр. кейс психотерапевта).
    /// Заполняется при создании контекста (orchestrator) из RequestMedia.
    pub json_files: String,
    pub request_media: Arc<RequestMedia>,
}

impl WorkflowContext {
    pub fn new(
        user_message: String,
        messages: Vec<ChatMessage>,
        history: Vec<ChatMessage>,
    ) -> Self {
        Self {
            user_message,
            node_outputs: HashMap::new(),
            messages,
            history,
            output_emitted: false,
            signals: HashMap::new(),
            executed_groups: std::collections::HashSet::new(),
            strategy_override: None,
            strategy_source: "файл графа",
            image_candidates: String::new(),
            video_image_candidates: String::new(),
            video_loras: String::new(),
            video_refmods: String::new(),
            refmod_image_candidates: String::new(),
            audio_candidates: String::new(),
            image_loras: String::new(),
            spreadsheet_files: String::new(),
            video_files: String::new(),
            mesh_files: String::new(),
            json_files: String::new(),
            request_media: Arc::new(RequestMedia::empty()),
        }
    }

    pub fn with_image_candidates(mut self, candidates: String) -> Self {
        self.image_candidates = candidates;
        self
    }

    pub fn with_video_image_candidates(mut self, candidates: String) -> Self {
        self.video_image_candidates = candidates;
        self
    }

    pub fn with_video_loras(mut self, block: String) -> Self {
        self.video_loras = block;
        self
    }

    pub fn with_video_refmods(mut self, block: String) -> Self {
        self.video_refmods = block;
        self
    }

    pub fn with_refmod_image_candidates(mut self, candidates: String) -> Self {
        self.refmod_image_candidates = candidates;
        self
    }

    pub fn with_audio_candidates(mut self, candidates: String) -> Self {
        self.audio_candidates = candidates;
        self
    }

    pub fn with_image_loras(mut self, block: String) -> Self {
        self.image_loras = block;
        self
    }

    pub fn with_spreadsheet_files(mut self, block: String) -> Self {
        self.spreadsheet_files = block;
        self
    }

    pub fn with_video_files(mut self, block: String) -> Self {
        self.video_files = block;
        self
    }

    pub fn with_mesh_files(mut self, block: String) -> Self {
        self.mesh_files = block;
        self
    }

    pub fn with_json_files(mut self, block: String) -> Self {
        self.json_files = block;
        self
    }

    pub fn with_request_media(mut self, rm: Arc<RequestMedia>) -> Self {
        self.request_media = rm;
        self
    }

    /// Тестовый помощник: кладёт сигнал в bus. В проде сигналы пишет
    /// `handle_step_output` (`step_output.rs`) из `StepOutput.signals`;
    #[cfg(test)] // используется только тестами; в прод-сборку не компилируется
    pub fn insert_signal(&mut self, key: String, value: serde_json::Value) {
        self.signals.insert(key, value);
    }

    /// Разрешает шаблонные переменные вида `{{ nodes.X.output.Y }}`,
    /// `{{ signals.<key> }}`, `{{ signals.<key>.<sub> }}` и `{{ user_message }}`
    pub fn resolve_template(&self, template: &str) -> String {
        let mut result = template.to_string();

        // {{ user_message }}
        result = result.replace(
            "{{ user_message }}",
            &super::nodes::user_message_text(self),
        );
        result = result.replace("{{ image_candidates }}", &self.image_candidates);
        result = result.replace("{{ video_image_candidates }}", &self.video_image_candidates);
        result = result.replace("{{ video_loras }}", &self.video_loras);
        result = result.replace("{{ video_refmods }}", &self.video_refmods);
        result = result.replace("{{ refmod_image_candidates }}", &self.refmod_image_candidates);
        result = result.replace("{{ audio_candidates }}", &self.audio_candidates);
        result = result.replace("{{ image_loras }}", &self.image_loras);
        result = result.replace("{{ spreadsheet_files }}", &self.spreadsheet_files);
        result = result.replace("{{ video_files }}", &self.video_files);
        result = result.replace("{{ mesh_files }}", &self.mesh_files);
        result = result.replace("{{ json_files }}", &self.json_files);

        // {{ signals }} — JSON-объект из signal bus (ключ → значение)
        if result.contains("{{ signals }}") {
            let signals_json =
                serde_json::to_string(&self.signals).unwrap_or_else(|_| "{}".to_string());
            result = result.replace("{{ signals }}", &signals_json);
        }

        // {{ signals.<key> }} — значение одного сигнала (строка — как есть).
        // Литералы не пересекаются: "{{ signals }}" не матчится внутри
        // "{{ signals.<key> }}" (после "signals" идёт точка, а не пробел+скобка).
        // Отсутствующий ключ остаётся литералом — как и у nodes.*: потребитель
        // (например custom_tool) обязан сам честно отказать на невалидном значении.
        for (key, value) in &self.signals {
            let placeholder = format!("{{{{ signals.{} }}}}", key);
            let val_str = match value {
                serde_json::Value::String(s) => s.clone(),
                _ => serde_json::to_string(value).unwrap_or_default(),
            };
            result = result.replace(&placeholder, &val_str);
        }

        // {{ signals.<key>.<sub> }} — вложенное поле сигнала-объекта (один
        // уровень вложенности, симметрично nodes.X.output.Y и dot-path условий
        // match_signal_path): напр. `## {{ signals.validator_report.pattern_type }}`.
        // Строка — как есть, не-строка — JSON-сериализация. Отсутствующее поле
        // остаётся литералом — потребитель честно откажет на невалидном значении.
        for (key, value) in &self.signals {
            if let Some(obj) = value.as_object() {
                for (sub, val) in obj {
                    let placeholder = format!("{{{{ signals.{}.{} }}}}", key, sub);
                    let val_str = match val {
                        serde_json::Value::String(s) => s.clone(),
                        _ => serde_json::to_string(val).unwrap_or_default(),
                    };
                    result = result.replace(&placeholder, &val_str);
                }
            }
        }

        // {{ messages }} — история сессии для LLM: только не-thought и не-signal сообщения
        // и только их content (без sub_calls — это UI-метаданные, а не переписка).
        if result.contains("{{ messages }}") {
            let history: Vec<serde_json::Value> = llm_history(&self.messages)
                .iter()
                .map(|m| {
                    serde_json::json!({
                        "type": m.msg_type,
                        "author": m.author,
                        "content": crate::infra::messages::content_with_attachments(m)
                    })
                })
                .collect();
            let msg_json = serde_json::to_string(&history).unwrap_or_else(|_| "[]".to_string());
            result = result.replace("{{ messages }}", &msg_json);
        }

        // {{ nodes.X.output }} и {{ nodes.X.output.Y }}
        for (node_id, output) in &self.node_outputs {
            let placeholder = format!("{{{{ nodes.{}.output }}}}", node_id);
            let output_str = serde_json::to_string(output).unwrap_or_default();
            result = result.replace(&placeholder, &output_str);

            if let Some(obj) = output.as_object() {
                for (key, val) in obj {
                    let key_placeholder = format!("{{{{ nodes.{}.output.{} }}}}", node_id, key);
                    let val_str = match val {
                        serde_json::Value::String(s) => s.clone(),
                        _ => serde_json::to_string(val).unwrap_or_default(),
                    };
                    result = result.replace(&key_placeholder, &val_str);
                }
            }
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(content: &str) -> ChatMessage {
        ChatMessage {
            id: Some("msg_1".to_string()),
            msg_type: "message".to_string(),
            content: content.to_string(),
            sub_calls: None,
            author: Some("user".to_string()),
            model: None,
            time_sec: None,
            attachments: None,
            phase: None,
            author_name: None,
        }
    }

    /// Политика видимости (28.10.2026): пути в тексте ВИДНЫ модели — и в
    /// `{{ user_message }}`, и в `{{ messages }}`. Проверяет обратное старой
    /// санитизации поведение: ничего не вырезается.
    #[test]
    fn templates_show_filesystem_paths() {
        let context = WorkflowContext::new(
            "open D:\\private\\image.png".to_string(),
            vec![message("saved /home/user/image.png")],
            Vec::new(),
        );
        let resolved = context.resolve_template("{{ user_message }} {{ messages }}");
        assert!(resolved.contains("D:\\private\\image.png"), "{}", resolved);
        assert!(resolved.contains("/home/user/image.png"), "{}", resolved);
    }

    /// `{{ signals.<key> }}` — значение одного сигнала: строка как есть,
    /// не-строка сериализуется, отсутствующий ключ остаётся литералом,
    /// литерал `{{ signals }}` (весь bus) не сломан.
    #[test]
    fn signals_dot_key_template_resolves_single_value() {
        let mut context = WorkflowContext::new("test".to_string(), vec![], vec![]);
        context.insert_signal("pattern_type".to_string(), serde_json::json!("2"));

        assert_eq!(
            context.resolve_template("## {{ signals.pattern_type }}"),
            "## 2",
            "строковое значение подставляется как есть"
        );

        context.insert_signal("obj".to_string(), serde_json::json!({"a": 1}));
        assert_eq!(
            context.resolve_template("{{ signals.obj }}"),
            r#"{"a":1}"#,
            "не-строка сериализуется в JSON"
        );

        assert_eq!(
            context.resolve_template("{{ signals.absent_key }}"),
            "{{ signals.absent_key }}",
            "отсутствующий ключ остаётся литералом (честный отказ downstream)"
        );

        let whole = context.resolve_template("{{ signals }}");
        assert!(
            whole.contains("pattern_type"),
            "литерал {{{{ signals }}}} обязан резолвиться в весь bus: {}",
            whole
        );
    }

    /// `{{ signals.<key>.<sub> }}` — вложенное поле сигнала-объекта (один
    /// уровень, симметрично nodes.X.output.Y): строка как есть, отсутствующее
    /// поле остаётся литералом; top-level форма не задевает вложенную
    /// (литералы различаются хвостом после ключа).
    #[test]
    fn signals_nested_field_template_resolves() {
        let mut context = WorkflowContext::new("test".to_string(), vec![], vec![]);
        context.insert_signal(
            "validator_report".to_string(),
            serde_json::json!({"e3": true, "pattern_type": "2"}),
        );

        assert_eq!(
            context.resolve_template("## {{ signals.validator_report.pattern_type }}"),
            "## 2",
            "вложенное строковое поле подставляется как есть"
        );

        // Не-строка сериализуется в JSON (симметрично nodes.X.output.Y).
        assert_eq!(
            context.resolve_template("{{ signals.validator_report.e3 }}"),
            "true"
        );

        // Отсутствующее поле — литерал (честный отказ downstream).
        assert_eq!(
            context.resolve_template("{{ signals.validator_report.absent }}"),
            "{{ signals.validator_report.absent }}"
        );

        // Top-level форма (весь объект) не матчится внутри вложенной.
        let both = context.resolve_template("{{ signals.validator_report }} | ## {{ signals.validator_report.pattern_type }}");
        assert!(
            both.starts_with(r#"{"e3":true,"pattern_type":"2"}"#),
            "top-level форма резолвится в весь объект: {}",
            both
        );
        assert!(both.ends_with("| ## 2"), "вложенная форма резолвится: {}", both);
    }

    /// Каталог image-лор (`{{ image_loras }}`, шаг 6 плана 01.11.26): резолвится
    /// шаблоном как `{{ video_loras }}` — иначе плейсхолдер уедет в промпт
    /// литералом и модель снова не увидит доступные стемы (эпистемическая дыра).
    #[test]
    fn image_loras_template_resolves() {
        let mut context = WorkflowContext::new("test".to_string(), vec![], vec![]);
        context.image_loras = "- alpha — тестовая лора\n".to_string();
        let resolved = context.resolve_template("Каталог:\n{{ image_loras }}");
        assert!(
            resolved.contains("- alpha — тестовая лора"),
            "{{{{ image_loras }}}} обязан резолвиться: {}",
            resolved
        );
        assert!(!resolved.contains("{{"), "литералов не осталось: {}", resolved);
    }

    /// Каталог RefMod-карточек (`{{ video_refmods }}`, RefMods Этап 1) резолвится
    /// шаблоном — зеркало image_loras-теста: плейсхолдер обязан уходить из промпта.
    #[test]
    fn video_refmods_template_resolves() {
        let mut context = WorkflowContext::new("test".to_string(), vec![], vec![]);
        context.video_refmods = "- alice — Алиса — тест (кадров: 3)\n".to_string();
        let resolved = context.resolve_template("Каталог:\n{{ video_refmods }}");
        assert!(
            resolved.contains("- alice — Алиса — тест"),
            "{{{{ video_refmods }}}} обязан резолвиться: {}",
            resolved
        );
        assert!(!resolved.contains("{{"), "литералов не осталось: {}", resolved);
    }

    /// Каталог JSON-вложений (`{{ json_files }}`) резолвится шаблоном — зеркало
    /// spreadsheet/video-каталогов: args ноды-импортёра обязаны получать список
    /// файлов, а не литерал-плейсхолдер.
    #[test]
    fn json_files_template_resolves() {
        let mut context = WorkflowContext::new("test".to_string(), vec![], vec![]);
        context.json_files = r#"[{"file_name":"case.json","file_path":"C:\\t\\case.json","origin":"current"}]"#.to_string();
        let resolved = context.resolve_template("Список: {{ json_files }}");
        assert!(
            resolved.contains("case.json"),
            "{{{{ json_files }}}} обязан резолвиться: {}",
            resolved
        );
        assert!(!resolved.contains("{{"), "литералов не осталось: {}", resolved);
    }
}
