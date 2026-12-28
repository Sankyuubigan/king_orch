use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

// ===========================================================================
// СЕРИАЛИЗАЦИЯ / СОХРАНЕНИЕ WORKFLOW (save_workflow)
// ===========================================================================
// Конвейер сохранения НАМЕРЕННО минимален и надёжен:
//
//     serde_yaml::to_string(&wf)  ->  separate_top_level_fields  ->  validate  ->  write
//
// Нативный вывод serde_yaml УЖЕ является валидным YAML, который корректно
// round-trip'ится (блочный sequence-элемент на отступе своего ключа — легален
// по спеке YAML). Любые строковые «докрутки» отступов (indent_block_sequences,
// protect_block_scalars и т.п.) были УДАЛЕНЫ как источник коррупции: они
// сдвигали вложенные последовательности под неверного родителя и портили
// block scalar (input/task), из-за чего файл становился невалидным
// ("did not find expected '-' indicator").
//
// separate_top_level_fields — единственная пост-обработка: только вставляет
// пустые строки между полями верхнего уровня (безопасно, не влияет на парсинг).
// Финальная валидация (re-parse) оставлена как последняя линия защиты:
// если сгенерированный YAML не парсится — файл НЕ записывается.
// ===========================================================================

/// Определение workflow — YAML граф маршрутизации
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDef {
    pub name: String,
    /// Описание графа для UI (карточка в выборе агентов).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Предлагать ли граф в КАТАЛОГЕ UI (Настройки → «Агенты в чате» → «Доступные агенты»).
    ///
    /// Решение АВТОРА графа, а не пользователя: `visible: false` убирает запись из каталога,
    /// чтобы служебный/экспериментальный граф не предлагался в общем списке. Пользовательский
    /// выбор «что показывать в списке чата» — отдельный сигнал (`agent_visibility` в конфиге).
    ///
    /// На ЗАПУСК не влияет: диспетчеризация по `file_stem` видимость не проверяет.
    ///
    /// Дефолт `true` + `skip_serializing_if` — у существующих графов поля нет и в файл оно
    /// не дописывается: сохранение графа из редактора не меняет YAML, который никто не просил.
    #[serde(default = "default_visible", skip_serializing_if = "is_true")]
    pub visible: bool,
    #[serde(skip)]
    pub file_stem: String,
    #[serde(skip)]
    pub parent_dir: String,
    /// Команда графа — каталог над `transitions/` (`agents/psychotherapist/transitions/x.yaml`
    /// → `Some("psychotherapist")`), `None` — файл не в структуре команды.
    ///
    /// Зачем: ссылки `agent:` внутри графа ЛОКАЛЬНЫ команде (`frontend/shadow_worker`,
    /// `planner`), а не глобальны. Без этой привязки резолв обязан был бы угадывать
    /// команду по имени, то есть снова стал бы лотереей (26.11.2026, Паттерн B).
    ///
    /// Выводится СТРУКТУРНО из пути, а не из содержимого: `agents_dir` при парсинге
    /// одного файла неизвестен (`parse_workflow_file` зовётся и на тест-фикстурах
    /// вне `agents/`), а правило «граф команды лежит в `<team>/transitions/`» —
    /// соглашение раскладки, которое проверяет `all_workflow_graph_agent_refs_resolve`.
    #[serde(skip)]
    pub team: Option<String>,
    #[serde(default)]
    pub config: Option<WorkflowConfig>,
    /// ЯВНО объявленная точка входа графа — `nodes[].id`.
    ///
    /// Serde-опционально: старый файл должен открываться в визуальном редакторе,
    /// иначе его нечем починить. Но на уровне движка поле ОБЯЗАТЕЛЬНО —
    /// резолвится единственным способом, `resolve_entry`. Фоллбэка на
    /// `nodes.first()` нет: порядок нод в YAML переписывает редактор при
    /// сохранении (порядок создания), поэтому позиция не является объявлением.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// Режим исполнения графа: `detailed` (по умолчанию) | `fused`.
    ///
    /// Дефолт ВСЕГДА `detailed`: без объявления фьюжится только то, что автор графа
    /// явно пометил (`NodeDef.group` + `GroupDef.fused_instruction`). Режима `auto`
    /// не существует — любая эвристика «модель достаточно сильная» была бы порогом
    /// без замера. Экономию пользователь включает сам и осознанно.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// Группы нод — аннотация графа для FUSED-режима и визуальные рамки на холсте.
    ///
    /// Это МЕТАДАННЫЕ, а не второй формат исполнения: плоский `nodes`/`edges` остаётся
    /// единственным источником правды по маршрутизации. Группа не добавляет ни новых
    /// переходов, ни новых прерываний — она только говорит «эти ноды можно схлопнуть
    /// в один вызов LLM с такой-то инструкцией».
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<GroupDef>,
    pub nodes: Vec<NodeDef>,
    pub edges: Vec<EdgeDef>,
}

/// Группа нод — схлопываемая кучка нод внутри одного хода (Turn).
///
/// Терминология (docs/new_ssot_type_agents.md, раздел «Терминология и названия»):
/// Session Stage (этап сессии, вне задачи) → Turn (ход) → **Group (группа нод)** → Node.
///
/// Группа НЕ хранит `on_success` и `interrupts`: переход группа→группа уже выражен
/// обычным ребром между нодами разных групп, а прерывание на человека — обычная нода
/// `note`. Второй источник правды разошёлся бы с рёбрами при первом же редактировании.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupDef {
    pub id: String,
    /// Человекочитаемое имя группы (рисуется в заголовке рамки на холсте).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Инструкция для FUSED-режима: вся группа выполняется одним вызовом LLM.
    /// Пусто/нет — группа работает только в Detailed (рамка на холсте остаётся).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fused_instruction: Option<String>,
    /// Агент-«исполнитель» группы в FUSED. Его `.md` даёт системный промпт,
    /// личность и `mcp_servers` (без них `tools` нечем разрешить).
    /// Если не задан — системным промптом служит сам `fused_instruction`,
    /// а `tools` обязан быть пустым.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fused_agent: Option<String>,
    /// Инструменты, доступные склеенному вызову группы (allowlist по именам).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Дополнительные ключи выхода, которые группа возвращает помимо фактов
    /// из `config.facts_file`: детерминированные роутеры графа читают их из
    /// `context.signals`, и склеенный вызов обязан их заполнить.
    ///
    /// Переиспользует контракт `FactDef` без нового типа: пустой `values` —
    /// boolean-ключ грамматики, непустой — строковый. `criteria` (если задан)
    /// уходит в промпт как объяснение ключа.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_fused_keys")]
    pub fused_keys: Vec<FactDef>,
    /// Явные координаты рамки. Приоритет: явное объявление > производное от bbox нод
    /// (нужно для создания пустой группы, у которой ещё нет нод).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_pos: Option<HashMap<String, i32>>,
    /// Явный размер рамки (`w`/`h`). Появляется, как только автор РАСТЯНУЛ рамку:
    /// до этого её геометрия выводится из bbox нод-участников, и хранить нечего.
    ///
    /// Наличие `ui_size` — это и есть признак «рамкой владеет автор»: без него
    /// рамка следует за нодами сама, с ним — перестаёт. Растяжение рамки двигает
    /// ТОЛЬКО рамку (как frame в Figma/Blender), поэтому свободное место внутри
    /// неё появляется само собой.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_size: Option<HashMap<String, i32>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkflowConfig {
    // --- Fact Extractor ---
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<FactDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<FactDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extractor_prompt: Option<String>,
    /// Дефолтный пресет параметров LLM для всех узлов workflow (имя из sampling_presets.json)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_llm_params: Option<String>,
    /// SSOT-дефолт фрейма (доп. системного промпта) для ВСЕХ нод `llm_worker` графа:
    /// путь к markdown-файлу относительно папки YAML-графа (как `config.facts_file`).
    ///
    /// Объявляется ОДИН раз на граф; нодовые поля `system_prompt_file` /
    /// `system_prompt_delivery` переопределяют дефолт ПО ПОЛЮ
    /// (`agent_frame::effective_frame`). Применяется только к `llm_worker`;
    /// резолв — `agent_frame::resolve_node_frame`, отсутствующий/пустой файл —
    /// та же ЯВНАЯ ошибка ноды, что и для нодового пути.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_system_prompt_file: Option<String>,
    /// Слот доставки дефолтного фрейма: `system` | `user_prefix` (дефолт контракта
    /// `system`). Валидация значения — `agent_frame::FrameDelivery::parse`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_system_prompt_delivery: Option<String>,
    /// Глобальный предохранитель от бесконечных циклов: макс. число выполненных узлов
    /// за один прогон workflow (default 200). При превышении — честная ошибка.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Авто-зона записи инструментов кодинга для этого пайплайна:
    /// `workdir` (по умолчанию) — рабочая директория чата; `workspace` —
    /// `<workdir>/.agents_workspace` (песочница аналитического пайплайна).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_root: Option<String>,
    /// Поведение при записи ВНЕ авто-зоны (`write_root`): `prompt` (по умолчанию,
    /// плашка юзеру) или `deny` (жёсткий запрет без плашки).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_outside: Option<String>,
}

impl WorkflowConfig {
    /// Вычислить авто-зону записи и политику вне неё.
    /// `workspace`/`agents_workspace` → `<workdir>/.agents_workspace`; иначе `workdir`.
    pub fn write_scope(&self, workdir: &Path) -> (PathBuf, crate::infra::WriteOutside) {
        let root = match self.write_root.as_deref() {
            Some("workspace") | Some("agents_workspace") => workdir.join(".agents_workspace"),
            _ => workdir.to_path_buf(),
        };
        let outside = self
            .write_outside
            .as_deref()
            .map(crate::infra::WriteOutside::parse)
            .unwrap_or(crate::infra::WriteOutside::Prompt);
        (root, outside)
    }
}

/// Внешний файл фактов (facts.yaml)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactsFile {
    #[serde(default)]
    pub extractor_prompt: Option<String>,
    #[serde(default)]
    pub facts: Vec<FactDef>,
    #[serde(default)]
    pub phases: Vec<FactDef>,
    /// Дополнительные (не-fact) поля выхода экстрактора — часть декларативного
    /// контракта. Например `rewritten_query` (string) в research-графе.
    #[serde(default)]
    pub output_fields: Vec<OutputFieldDef>,
}

/// `Default`/`PartialEq` — чтобы `FactDef` можно было переиспользовать как
/// описание ключа выхода склеенного вызова группы (`GroupDef.fused_keys`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FactDef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
    /// Допустимые значения enum-факта. Пусто — обычный boolean-факт (true/false).
    /// Непусто — факт кодируется строкой из набора (например `new|history|none`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

/// Декларативное поле выхода экстрактора фактов (кроме boolean-фактов).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputFieldDef {
    pub id: String,
    /// "boolean" | "string" (по умолчанию "string")
    #[serde(default = "default_output_type")]
    pub field_type: String,
    /// Обязательность поля в JSON-ответе (по умолчанию true)
    #[serde(default = "default_true")]
    pub required: bool,
}

fn default_output_type() -> String {
    "string".to_string()
}

fn default_true() -> bool {
    true
}

/// Дефолт для `WorkflowDef::visible`: граф без объявления поля виден, как раньше.
fn default_visible() -> bool {
    true
}

/// `skip_serializing_if` для `visible`: в YAML пишется ТОЛЬКО `visible: false`.
/// Иначе первое сохранение из редактора дописало бы `visible: true` в каждый граф
/// и раздуло диффы так, что настоящее изменение стало бы невидимым.
fn is_true(flag: &bool) -> bool {
    *flag
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriorityCase {
    pub key: String,
    #[serde(rename = "to")]
    pub to: String,
}

/// Условие для condition_router: лист либо вложенная группа (рекурсия).
///
/// Лист (`Rule`): `field` + `equals`. `field` с точкой (`signal.field`) — доступ
/// к signal bus; без точки — сначала значение факта из signal bus (если есть),
/// иначе проверка существования отчёта агента в сессии.
///
/// Группа (`Group`): свои дочерние условия + `logic` ("any"/"all", по умолчанию
/// "any"). Вложенность позволяет выражать `new OR (history AND no-report)`.
/// Untagged: старые плоские массивы `[{field, equals}, ...]` десериализуются
/// как `Vec<Rule>` без правок существующих YAML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConditionNode {
    Rule {
        field: String,
        equals: serde_json::Value,
    },
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        logic: Option<String>,
        conditions: Vec<ConditionNode>,
    },
}

/// Десериализатор `cases_priority`: принимает и массив `[{key, to}, ...]`, и мапу
/// `{key: to}`. Строгий: не-строчные `key`/`to` (незакавыченный `true`, число,
/// `null`), отсутствующее поле, элемент не-объект и любой другой YAML — ошибка
/// десериализации с местом. Снисходительный разбор такой кейс тихо выкидывал:
/// ветка маршрута исчезала, а граф выглядел рабочим.
fn deserialize_cases_priority<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<PriorityCase>>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error;

    let value = serde_json::Value::deserialize(deserializer)?;

    let text = |place: String, value: &serde_json::Value| -> Result<String, D::Error> {
        value.as_str().map(str::to_string).ok_or_else(|| {
            Error::custom(format!("{place}: ожидалась строка, получено {value}"))
        })
    };
    let field = |place: String, value: Option<&serde_json::Value>| -> Result<String, D::Error> {
        value
            .ok_or_else(|| Error::custom(format!("{place}: поля нет")))
            .and_then(|value| text(place, value))
    };

    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Array(items) => items
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                let place = format!("cases_priority[{index}]");
                let fields = match &item {
                    serde_json::Value::Object(fields) => fields,
                    other => {
                        return Err(Error::custom(format!(
                            "{place}: ожидался объект {{key, to}}, получено {other}"
                        )))
                    }
                };
                Ok(PriorityCase {
                    key: field(format!("{place}.key"), fields.get("key"))?,
                    to: field(format!("{place}.to"), fields.get("to"))?,
                })
            })
            .collect::<Result<Vec<_>, D::Error>>()
            .map(Some),
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(key, to)| {
                let to = text(format!("cases_priority[{key}].to"), &to)?;
                Ok(PriorityCase { key, to })
            })
            .collect::<Result<Vec<_>, D::Error>>()
            .map(Some),
        other => Err(Error::custom(format!(
            "cases_priority: ожидался массив {{key, to}} или мапа {{key: to}}, получено {other}"
        ))),
    }
}

/// Десериализатор `fused_keys`: принимает и короткую форму `[имя_ключа, ...]`
/// (boolean-ключ), и полную `[{id: ..., values: [...]}, ...]` (string/enum-ключ
/// с необязательным пояснением `criteria`).
///
/// Короткая форма нужна для массового случая: большинство ключей — обычные
/// boolean-факты, и заставлять автора писать по строке на каждый — чисто шум.
fn deserialize_fused_keys<'de, D>(deserializer: D) -> Result<Vec<FactDef>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum KeyItem {
        Short(String),
        Full(FactDef),
    }

    let items: Vec<KeyItem> = Vec::deserialize(deserializer)?;
    Ok(items
        .into_iter()
        .map(|item| match item {
            KeyItem::Short(id) => FactDef {
                id,
                ..Default::default()
            },
            KeyItem::Full(def) => def,
        })
        .collect())
}

/// Канонические значения `output_type` ноды `llm_worker`.
///
/// `frontend` — результат публикуется в чат пользователю (в сессии хранится
/// как `type: "message"`); `backend` — внутренний отчёт коллегам (в сессии
/// `type: "thought"`, дефолт). Legacy имена `message`/`thought` канонизируются
/// при десериализации (`deserialize_output_type`): старые графы грузятся,
/// редактор сохраняет уже канонические значения.
pub const OUTPUT_TYPE_FRONTEND: &str = "frontend";
pub const OUTPUT_TYPE_BACKEND: &str = "backend";

/// Канонизация значения `output_type`: legacy (`message` → `frontend`,
/// `thought` → `backend`). Неизвестная строка проходит как есть — молча
/// переписывать её на канон нельзя: опечатка автора должна остаться видимой
/// (в исполнении неизвестное трактуется как `backend`, см. `session_msg_type`).
pub fn canonical_output_type(raw: &str) -> String {
    match raw.trim() {
        "message" => OUTPUT_TYPE_FRONTEND.to_string(),
        "thought" => OUTPUT_TYPE_BACKEND.to_string(),
        other => other.to_string(),
    }
}

/// Десериализатор `output_type`: канонизирует legacy-имена в точке входа.
/// SSOT: все пути чтения нод (загрузка YAML и сохранение из редактора) идут
/// через serde, поэтому нормализация живёт здесь одна.
fn deserialize_output_type<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.map(|v| canonical_output_type(&v)))
}

impl NodeDef {
    /// Публикует ли нода результат в чат пользователю (стрим ответа +
    /// `output_emitted`). Канон: `output_type: frontend`.
    pub fn publishes_to_chat(&self) -> bool {
        self.output_type.as_deref() == Some(OUTPUT_TYPE_FRONTEND)
    }

    /// Тип сообщения сессии для результата ноды: `frontend` → `message`
    /// (история чата, она инжектится всем агентам автоматически), иначе —
    /// `thought` (внутренний отчёт). Дефолт поля (None) — `backend`.
    pub fn session_msg_type(&self) -> &'static str {
        if self.publishes_to_chat() {
            "message"
        } else {
            "thought"
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeDef {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: NodeType,
    /// Принадлежность к группе нод (`WorkflowDef.groups[].id`).
    ///
    /// В DETAILED-режиме поле ничего не меняет — это чистая аннотация для холста.
    /// В FUSED-режиме ноды одной группы схлопываются в один вызов LLM по
    /// `GroupDef.fused_instruction`. Пусто — нода вне групп, всегда отдельным вызовом.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_object: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Куда публикуется результат ноды: `frontend` (в чат; legacy `message`)
    /// или `backend` (внутренний отчёт; legacy `thought`, дефолт). Legacy-имена
    /// канонизируются при десериализации — см. `canonical_output_type`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_output_type"
    )]
    pub output_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequential_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub true_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub false_to: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "is_cases_empty",
        deserialize_with = "deserialize_cases_priority"
    )]
    pub cases_priority: Option<Vec<PriorityCase>>,
    /// Условия для condition_router (рекурсивные: листы и группы).
    /// `field` с точкой = доступ к сигналу (`signal.field`), без точки = значение
    /// факта из signal bus или существование отчёта агента (`agent_id`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<ConditionNode>,
    /// Логика комбинирования условий condition_router: "any" | "all" (по умолчанию "any")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statuses: Option<serde_yaml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject_response: Option<Vec<String>>,
    /// Жёсткие зависимости узла: ссылки, ОБЯЗАННЫЕ быть в `inject_response`.
    ///
    /// `inject_response` — контекст: отчёт может отсутствовать, если нода-
    /// производитель не выполнялась на этом пути/в истории (ветка графа), и узел
    /// получает явную пометку `[Ответ не найден]`. `inject_response_required` —
    /// иная семантика: отчёт обязателен, его отсутствие делает работу узла
    /// «вслепую» и узел НЕ выполняется — workflow падает честной ошибкой
    /// (`reports::build_injected_reports` → `Err`). Каждая ссылка обязана быть
    /// объявлена и в `inject_response` (проверяется загрузкой/сохранением графа,
    /// `REQUIRED_REF_UNRESOLVED`/`INJECT_REQUIRED_NOT_IN_INJECT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject_response_required: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problems: Option<String>,
    /// Текст, выводимый в чат пользователя как системное сообщение (независим от заметки `input`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_message: Option<String>,
    /// Визуальные координаты для редактора графов (x, y)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_pos: Option<HashMap<String, i32>>,
    /// Нода отключена (не выполняется при активации workflow)
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// Имя пресета параметров LLM из sampling_presets.json (переопределяет default_llm_params)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_params: Option<String>,
    /// Опциональный ДОПОЛНИТЕЛЬНЫЙ системный промпт ноды: путь к markdown-файлу
    /// относительно папки YAML-графа (прецедент `config.facts_file`).
    ///
    /// Текст — бизнес-логика автора агента; движок вставляет его отдельным
    /// сообщением сразу после главного системного промпта агента и ПЕРЕД всей
    /// историей переписки (`agent_frame::resolve_node_frame`). Слоты доставки
    /// (`system_prompt_delivery`): `system` (отдельное system-сообщение, дефолт)
    /// и `user_prefix` (user-сообщение в той же позиции). Позиция «до контента» —
    /// часть контракта, см. `agent_frame.rs` (модульная док-строка).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_file: Option<String>,
    /// Слот доставки фрейма: `system` | `user_prefix` (дефолт `system`).
    /// Валидация значения — через `agent_frame::FrameDelivery::parse`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_delivery: Option<String>,
    /// Максимум выполнений узла за один прогон workflow (default 1 = ровно один раз,
    /// как было с visited-логикой). Значение >1 разрешает циклы через рёбра графа:
    /// узел перевыполняется до лимита, выход из цикла — через switch/condition_check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_visits: Option<u32>,
    /// Имя нативного тула (`custom_tool_call`) из реестра
    /// `domain::agent_tools::NATIVE_TOOLS`.
    ///
    /// Единственный способ объявить реализацию ноды: Deno-путь удалён 04.12.2026
    /// вместе с полем `tool_file` (все L4-тулы агентов портированы на Rust,
    /// `agents/*/tools/*.ts` → `archive/agent_tools/`). Старый YAML с `tool_file`
    /// загрузится без ошибки парсера, но нода останется без реализации —
    /// `editor_fidelity::CUSTOM_TOOL_NATIVE_MISSING` + честный отказ рантайма.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tool: Option<String>,
    /// Аргументы кастомного тула: плоский JSON-объект; строковые значения проходят
    /// `context.resolve_template` (шаблоны вида `{{ nodes.X.output.Y }}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<HashMap<String, serde_yaml::Value>>,
    /// Папка с файлами вложений (`custom_tool_call` + `output_message`) относительно
    /// папки YAML-графа: из `output.cards[].image_file` собираются ChatAttachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments_dir: Option<String>,
    /// Создать сообщение в чат с содержимым output и вложениями карт
    /// (`custom_tool_call`). Дефолт false — output доступен только шаблонам.
    #[serde(default, skip_serializing_if = "is_false")]
    pub output_message: bool,
}

fn is_false(b: &bool) -> bool {
    !b
}

fn is_cases_empty(v: &Option<Vec<PriorityCase>>) -> bool {
    v.as_ref().map_or(true, |v| v.is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum NodeType {
    #[default]
    LlmWorker,
    LlmFactExtractor,
    LlmFreeform,
    SystemCondition,
    SubWorkflow,
    Switch,
    LlmSequentialSwitch,
    ConditionCheck,
    Return,
    #[serde(rename = "signal_router")]
    SignalRouter,
    #[serde(rename = "condition_router")]
    ConditionRouter,
    Note,
    /// Точка входа графа — текст, который пользователь отправил в чат.
    /// Источник данных: 0 входов, 1 выход, LLM не вызывается.
    UserMessage,
    /// Кастомный тул: детерминированный бизнес-код команды агента, исполняемый
    /// НАТИВНО в процессе хоста (`native_tool` из `domain::agent_tools`).
    /// LLM не вызывается; результат — JSON-объект → `NodeResult.output`.
    CustomToolCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeDef {
    #[serde(default)]
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
    #[serde(default)]
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

/// Пути с уже залогированной ошибкой загрузки (за сеанс).
///
/// Ресканы каталога (сохранение графа, предпросмотр) не должны дублировать
/// ERROR: у юзера в установленной копии остаются файлы-призраки (в репо
/// удалены, Tauri обновляет ресурсы аддитивно), и каждый рескан повторял
/// один и тот же ERROR (лог юзера 01.11.26). Ключ — (путь, текст ошибки):
/// та же ошибка подавляется, НОВАЯ ошибка по тому же пути логируется.
fn should_log_workflow_error(path: &Path, e: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<(PathBuf, String)>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .expect("workflow error dedup mutex")
        .insert((path.to_path_buf(), e.to_string()))
}

pub fn load_workflows(agents_dir: &Path) -> Result<Vec<WorkflowDef>, String> {
    let mut workflows = Vec::new();
    let mut yaml_files = Vec::new();
    collect_yaml_files(agents_dir, &mut yaml_files);
    // Каталог агентов — для проверки ВСЕХ ссылок графа (`agent`, `inject_response`,
    // `inject_response_required`, `required`, `fused_agent`) до допуска графа к
    // исполнению. Пустой каталог (временный воркспейс/стенд) проверку отключает:
    // там ссылки легально указывают на внешних авторов.
    let agents = crate::domain::agent_manager::load_agents(agents_dir).unwrap_or_default();
    for path in yaml_files {
        match discover_workflow_file(&path) {
            // Файл не объявляет себя графом — это файл данных (facts.yaml,
            // правила валидации, словари). Молча пропускаем, ровно как
            // `load_agents` молча игнорирует `.md` без frontmatter агента.
            Ok(None) => {}
            Ok(Some(wf)) => {
                // Неразрешённая ссылка — отказ загрузки, как отсутствующий entry:
                // граф, который ищет отчёты по несуществующему автору, в рантайме
                // печатал бы `[отчёт не найден]` прямо в чат (кейс `quick_finder`).
                let violations = super::ref_check::collect_ref_diagnostics(&wf, &agents);
                if violations.is_empty() {
                    workflows.push(wf);
                } else {
                    let e = format!(
                        "неразрешённые ссылки на агентов: {}",
                        violations
                            .iter()
                            .map(|d| format!("{} — {}", d.location, d.message))
                            .collect::<Vec<_>>()
                            .join("; ")
                    );
                    if should_log_workflow_error(&path, &e) {
                        log::error!(
                            "[workflow_engine] Ошибка загрузки {}: {} (повторы за сеанс подавлены; \
                             если файла уже нет в репо — это файл-призрак в установленной копии, \
                             почистите папку agents)",
                            path.display(),
                            e
                        );
                    }
                }
            }
            Err(e) => {
                if should_log_workflow_error(&path, &e) {
                    log::error!(
                        "[workflow_engine] Ошибка загрузки {}: {} (повторы за сеанс подавлены; если файла уже нет в репо — это файл-призрак в установленной копии, почистите папку agents)",
                        path.display(),
                        e
                    );
                }
            }
        }
    }
    Ok(workflows)
}

/// Загрузить YAML-файл как граф, ОТЛИЧИВ «это не граф» от «это сломанный граф».
///
/// `Ok(None)` — файл не объявляет себя графом. `Ok(Some(wf))` — валидный граф.
/// `Err` — файл заявил себя графом, но не проходит контракт `WorkflowDef`
/// (включая проверку `entry`: без явной точки входа граф не запускается).
pub(super) fn discover_workflow_file(path: &Path) -> Result<Option<WorkflowDef>, String> {
    let source = read_yaml_source(path)?;
    if !declares_graph(&source) {
        return Ok(None);
    }
    let wf = into_workflow(source, path)?;
    // Точка входа проверяется ЗДЕСЬ, на загрузке движком, а не в `run_workflow`:
    // сломанный граф не должен попасть в список entry points агентов, где он выглядел
    // бы рабочим до момента запуска. Редактор читает файл другим путём
    // (`parse_workflow_file` → `read_workflow_file`) и валидирует entry диагностикой,
    // поэтому старый файл остаётся открываемым и чинимым.
    resolve_entry(&wf).map_err(|e| e.to_string())?;
    // Мёртвые связи `inject_response` (frontend-агент в списке инжекта) — отказ
    // загрузки, как и отсутствующий entry: конфиг не должен врать о реальной
    // топологии, а рантайм-гвард молча вырезал такие ссылки месяцами (27.11.2026).
    // Редактор открывает файл через `read_workflow_file` и показывает эту же
    // проблему диагностикой `INJECT_RESPONSE_FRONTEND_AGENT` — чинить есть чем.
    let inject_violations = super::inject_response_check::collect_inject_response_diagnostics(&wf);
    if !inject_violations.is_empty() {
        return Err(format!(
            "мёртвые связи inject_response (frontend-агент инжектится впустую): {}",
            inject_violations
                .iter()
                .map(|d| format!("{} — {}", d.location, d.message))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    // `signal_router` без `default` обязан покрывать кейсами весь enum поля
    // сигнала: непокрытое значение — тупик «ветка не может продолжиться» в
    // рантайме, после хода модели, хотя множество значений известно статически
    // (19.12.2026). Та же логика: отказ загрузки + диагностика в редакторе
    // (`SIGNAL_ROUTER_*`), чтобы файл было чем починить.
    let router_violations = super::signal_router_check::collect_signal_router_diagnostics(&wf);
    if !router_violations.is_empty() {
        return Err(format!(
            "signal_router без default не покрывает значения поля сигнала: {}",
            router_violations
                .iter()
                .map(|d| format!("{} — {}", d.location, d.message))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    // Нативный тул (`native_tool`) обязан быть в реестре Rust-портов: опечатка
    // иначе дошла бы до рантайма и выглядела как поломка графа. Та же логика,
    // что у `ref_check`: fail-fast при загрузке + диагностика в редакторе
    // (`NATIVE_TOOL_UNKNOWN`), чтобы файл было чем починить.
    //
    // Нода БЕЗ `native_tool` — такая же мёртвая ветка: Deno-путь удалён
    // (04.12.2026), старое `tool_file` больше не исполняется. Граф с ней не
    // грузится, редактор показывает `CUSTOM_TOOL_NATIVE_MISSING` и
    // `YAML_FIELD_DROPPED` на самом `tool_file` — чинить есть чем.
    let missing_native: Vec<String> = wf
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::CustomToolCall)
        .filter(|n| {
            n.native_tool
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
        })
        .map(|n| n.id.clone())
        .collect();
    if !missing_native.is_empty() {
        return Err(format!(
            "ноды custom_tool_call без native_tool (Deno-путь удалён, старое tool_file не \
             исполняется; доступны: {}): {}",
            crate::domain::agent_tools::known_tools().join(", "),
            missing_native.join(", ")
        ));
    }
    let unknown_native: Vec<String> = wf
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::CustomToolCall)
        .filter_map(|n| {
            n.native_tool
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|name| (n.id.clone(), name.to_string()))
        })
        .filter(|(_, name)| !crate::domain::agent_tools::exists(name))
        .map(|(id, name)| format!("{id}: '{name}'"))
        .collect();
    if !unknown_native.is_empty() {
        return Err(format!(
            "неизвестные нативные тулы (нет в реестре, доступны: {}): {}",
            crate::domain::agent_tools::known_tools().join(", "),
            unknown_native.join("; ")
        ));
    }
    Ok(Some(wf))
}

/// Корневой признак графа — секция `nodes:`.
///
/// Это не эвристика и не соглашение об имени файла: `WorkflowDef::nodes`
/// объявлено обязательным полем без `#[serde(default)]`, поэтому наличие ключа
/// `nodes` — это ровно то, чем файл ДЕКЛАРИРУЕТ себя как граф. Отсутствие
/// ключа означает «это не граф», и файл не является ошибкой загрузки.
/// Никаких списков папок/имён: признак берётся из самого документа.
///
/// Ключ `groups` тоже объявляет граф. Объявление секции `groups:` при
/// отсутствующем `nodes:` — это сломанный фазовый граф (есть рамки, нечего
/// исполнять), и он обязан дать ЧЕСТНУЮ ошибку загрузки, а не раствориться
/// среди файлов данных: молчаливый пропуск выглядел бы как «файла нет».
fn declares_graph(source: &serde_yaml::Value) -> bool {
    source.as_mapping().is_some_and(|m| {
        m.contains_key(&serde_yaml::Value::String("nodes".into()))
            || m.contains_key(&serde_yaml::Value::String("groups".into()))
    })
}

fn read_yaml_source(path: &Path) -> Result<serde_yaml::Value, String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("Не удалось прочитать {}: {}", path.display(), e))?;
    serde_yaml::from_str(&content)
        .map_err(|e| format!("Ошибка парсинга YAML {}: {}", path.display(), e))
}

fn into_workflow(source: serde_yaml::Value, path: &Path) -> Result<WorkflowDef, String> {
    let mut wf: WorkflowDef = serde_yaml::from_value(source)
        .map_err(|e| format!("Ошибка парсинга YAML {}: {}", path.display(), e))?;
    wf.file_stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    wf.parent_dir = path
        .parent()
        .unwrap_or(Path::new("."))
        .to_string_lossy()
        .to_string();
    wf.team = team_of_workflow_path(path);
    // «Сломанный граф не должен выглядеть рабочим» (паттерн невалидного entry):
    // остатки сентинела END делают отказ загрузки явным с точной локацией,
    // а не тихой потерей ребра в визуальном редакторе.
    reject_end_sentinel(&wf)?;
    // «Сломанный граф не должен выглядеть рабочим» (тот же стиль, что у
    // отсутствующего entry): мёртвый signal-контракт виден в логе при
    // загрузке, а не только после того, как Model 3 вернул пустой ответ.
    log_dead_signal_contracts(&wf);
    // Тот же стиль: недостижимые из entry ноды — потерянная ветка, прогон
    // молча оборвётся на предыдущей ноде без единого сообщения пользователю.
    log_unreachable_nodes(&wf);
    Ok(wf)
}

/// Строка-сентинел конца ветки (`nodes::END_SENTINEL`) и её легаси-форма.
///
/// Сентинел УДАЛЁН из формата файлов: конец ветки = отсутствие исходящих
/// рёбер (нода-терминал). Единая точка распознавания остатков — гейт
/// загрузчика и диагностика редактора не должны разойтись в строках.
pub(crate) fn is_end_sentinel(value: &str) -> bool {
    value == super::nodes::END_SENTINEL || value == "__END__"
}

/// Гейт формата: граф с сентинелом END не загружается движком.
///
/// Рёбра `to: END` и END в полях маршрутизации — легаси, который рантайм
/// трактовал как «стоп» (семантически то же, что отсутствие исходящих рёбер),
/// а визуальный редактор считал повреждением: рисовал «YAML повреждён» и
/// тихо терял такие рёбра при сохранении. Теперь формат таких значений не
/// содержит, и загрузчик отказывает с точной локацией и инструкцией.
///
/// Гейт живёт здесь, в загрузчике, а НЕ в `read_workflow_file`: редактор
/// парсит файл своим путём (`serde_yaml::from_value` в `api/graph.rs`) и
/// обязан открывать старый файл с диагностикой `END_SENTINEL_DEPRECATED`,
/// иначе его нечем чинить. `find_next_node` и guard очереди в `mod.rs`
/// остаются как defense-in-depth — мёртвый, но безвредный код.
fn reject_end_sentinel(wf: &WorkflowDef) -> Result<(), String> {
    const REASON: &str =
        "сентинел END удалён из формата: конец ветки = отсутствие исходящих рёбер";
    for (index, edge) in wf.edges.iter().enumerate() {
        if is_end_sentinel(&edge.to) {
            return Err(format!(
                "В workflow '{}' ребро edges[{}] ('{}' → '{}') использует {}. \
                 Удали это ребро — нода-источник станет терминальной",
                wf.name, index, edge.from, edge.to, REASON
            ));
        }
    }
    for node in &wf.nodes {
        let routes = [
            ("default", node.default.as_deref()),
            ("sequential_to", node.sequential_to.as_deref()),
            ("true_to", node.true_to.as_deref()),
            ("false_to", node.false_to.as_deref()),
        ];
        for (field, target) in routes {
            if let Some(target) = target {
                if is_end_sentinel(target) {
                    return Err(format!(
                        "В workflow '{}' поле nodes[id={}].{} = '{}' использует {}. \
                         Удали это поле маршрута",
                        wf.name, node.id, field, target, REASON
                    ));
                }
            }
        }
        if let Some(cases) = &node.cases_priority {
            for (index, case) in cases.iter().enumerate() {
                if is_end_sentinel(&case.to) {
                    return Err(format!(
                        "В workflow '{}' поле nodes[id={}].cases_priority[{}].to = '{}' \
                         использует {}. Удали это поле маршрута",
                        wf.name, node.id, index, case.to, REASON
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Один агрегированный `log::error!` на граф: список мёртвых пар одной
/// строкой, чтобы не флудить лог на каждый узел.
fn log_dead_signal_contracts(wf: &WorkflowDef) {
    let dead = super::signal_consumer_check::collect_dead_signal_diagnostics(wf);
    if dead.is_empty() {
        return;
    }
    let summary: Vec<String> = dead
        .iter()
        .map(|d| format!("{}: {}", d.location, d.message))
        .collect();
    log::error!(
        "[workflow_engine] график '{}' содержит мёртвые signal-контракты: {}",
        wf.name,
        summary.join(" | ")
    );
}

/// Ноды, недостижимые из entry, видны в логе при загрузке движком —
/// так же, как мёртвые signal-контракты. Граф остаётся загружаемым
/// (работающая часть графа лучше неработающей вовсе), но сломанным он
/// выглядеть не имеет права. Расчёт достижимостия — единственная точка
/// правды в `editor_fidelity::reachable_node_ids` (та же функция питает
/// диагностику редактора `NODE_UNREACHABLE_FROM_ENTRY`).
fn log_unreachable_nodes(wf: &WorkflowDef) {
    let reached = super::editor_fidelity::reachable_node_ids(wf);
    if reached.is_empty() {
        return;
    }
    let lost: Vec<&str> = wf
        .nodes
        .iter()
        .map(|node| node.id.as_str())
        .filter(|id| !reached.contains(*id))
        .collect();
    if lost.is_empty() {
        return;
    }
    log::error!(
        "[workflow_engine] график '{}' содержит ноды, недостижимые из entry ({}): \
         маршрут в них потерян — ветка оборвётся молча, пользователь не получит ответ",
        wf.name,
        lost.join(", ")
    );
}

fn collect_yaml_files(dir: &Path, files: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_yaml_files(&path, files);
            } else if path
                .extension()
                .map_or(false, |e| e == "yaml" || e == "yml")
            {
                files.push(path);
            }
        }
    }
}

pub fn parse_workflow_file(path: &Path) -> Result<WorkflowDef, String> {
    // Внешние facts.yaml / statuses.yaml НЕ вливаются в config.facts при парсинге.
    // Они загружаются лениво в fact_extractor::build_extractor_prompt() при выполнении.
    // Это гарантирует, что save_workflow() не запишет дублированные facts в workflow YAML.
    //
    // Здесь путь задан ЯВНО (редактор графов, pipeline-тест), поэтому «файл не
    // граф» здесь невозможно и любая ошибка — честная ошибка файла.
    into_workflow(read_yaml_source(path)?, path)
}

/// Канонический ID графа — тот же вид, что у `.md` агентов: путь от корня
/// `agents/` без `.yaml` (`psychotherapist/transitions/main_conversation_flow`).
///
/// Считается из `parent_dir` + `file_stem`, а не из `agents_dir`: граф грузится
/// и из тест-фикстур вне `agents/` (`parse_workflow_file`), где отрезать корень
/// нечего. У фикстуры ID получается относительным путём от её собственного
/// родителя — этого достаточно: фикстура не участвует в каталоге entry points.
pub fn canonical_workflow_id(wf: &WorkflowDef) -> String {
    let dir = Path::new(&wf.parent_dir);
    let mut parts: Vec<String> = Vec::new();
    for c in dir.components() {
        match c {
            std::path::Component::Normal(s) => {
                parts.push(s.to_string_lossy().to_string());
            }
            std::path::Component::ParentDir => {
                // `..` не раскрываем: ID фикстуры не обязан быть глобально уникальным.
                parts.push("..".to_string());
            }
            _ => {}
        }
    }
    // Корень `agents/` в ID не входит: последний сегмент пути перед `transitions`
    // — команда, её оставляем.
    if let Some(idx) = parts.iter().rposition(|p| p == "agents") {
        parts.drain(..=idx);
    }
    parts.push(wf.file_stem.clone());
    parts.join("/")
}

/// Резолв графа по каноническому ID или по имени (для совместимости с UI).
///
/// Порядок строгий: сначала точное совпадение канонического ID (это то, что
/// отдаёт `AgentEntry.id`), затем — `file_stem`, затем — `name`. Фоллбэк по
/// `file_stem`/`name` нужен ТОЛЬКО для ручного выбора из UI/тестов; в резолве
/// агентов внутри графа такого фоллбэка нет и быть не должно.
pub fn resolve_workflow<'a>(
    workflows: &'a [WorkflowDef],
    reference: &str,
) -> Option<&'a WorkflowDef> {
    let norm = reference.trim().replace('\\', "/");
    let norm = norm
        .trim_end_matches(".yaml")
        .trim_end_matches(".yml")
        .to_string();
    workflows
        .iter()
        .find(|wf| canonical_workflow_id(wf) == norm)
        .or_else(|| workflows.iter().find(|wf| wf.file_stem == norm))
        .or_else(|| workflows.iter().find(|wf| wf.name == reference.trim()))
}

/// Команда графа по его пути: каталог над `transitions/`.
///
/// `agents/psychotherapist/transitions/main_conversation_flow.yaml` →
/// `Some("psychotherapist")`; `test_cases/fixtures/x/workflow.yaml` → `None`
/// (фикстура вне структуры команды — ссылки в ней резолвятся как глобальные).
///
/// Правило структурное: имя каталога-родителя обязано быть ровно `transitions`.
/// Иначе `agents/<team>/experiments/validator_layers.yaml` (файл ДАННЫХ стенда,
/// а не граф) получил бы команду и его ссылки резолвились бы как локальные —
/// то есть проверка формы зависела бы от того, где файл лежит, а не от того,
/// чем он является.
pub(crate) fn team_of_workflow_path(path: &Path) -> Option<String> {
    let parent = path.parent()?;
    if parent.file_name()? != "transitions" {
        return None;
    }
    parent
        .parent()?
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
}

/// Резолв ссылки на агента ВНУТРИ графа — единственная точка для нод и тестов.
///
/// `team` берётся из самого графа ([`WorkflowDef::team`]), а не передаётся
/// вызывающим: иначе каждый call-site мог бы забыть её и тихо получить
/// глобальный резолв (призрак из другой команды снова стал бы кандидатом).
pub fn resolve_agent_in_workflow<'a>(
    agents: &'a [crate::domain::agent_manager::AgentProfile],
    workflow: &WorkflowDef,
    reference: &str,
) -> Result<&'a crate::domain::agent_manager::AgentProfile, crate::domain::agent_manager::AgentResolveError>
{
    crate::domain::agent_manager::resolve_agent(agents, workflow.team.as_deref(), reference)
}

/// Единственный способ узнать точку входа графа.
///
/// Контракт жёсткий: `entry` обязан быть объявлен, указывать на существующую ноду
/// **и эта нода обязана быть `user_message`**. Никакого отката на `nodes.first()` —
/// порядок нод в YAML переписывает визуальный редактор при сохранении (в порядке
/// создания), поэтому позиция не является объявлением о намерении.
///
/// Требование типа — не стилистика, а условие работоспособности: текст
/// пользователя попадает в граф только через ноду `user_message`.
pub fn resolve_entry(workflow: &WorkflowDef) -> Result<&NodeDef, String> {
    let entry = workflow
        .entry
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .ok_or_else(|| {
            format!(
                "В workflow '{}' не объявлена точка входа: добавь поле `entry:` верхнего уровня со ссылкой на узел типа user_message",
                workflow.name
            )
        })?;

    let node = workflow
        .nodes
        .iter()
        .find(|n| n.id == entry)
        .ok_or_else(|| {
            format!(
                "Точка входа '{}' в workflow '{}' не существует среди nodes[].id",
                entry, workflow.name
            )
        })?;

    // Тип входа проверяется здесь, а не в редакторе: иначе граф, где входом
    // назначена любая нода, ЗАГРУЖАЛСЯ и молча стартовал не с пользовательского
    // текста. Нода `user_message` не выполнялась, её вывод не создавался, и
    // `{{ nodes.user_message.output.text }}` уезжал в промпт дословно.
    // Проверка делает такое состояние невозможным, а не «заметным в редакторе».
    if node.node_type != NodeType::UserMessage {
        return Err(format!(
            "Точка входа '{}' в workflow '{}' имеет тип {:?}, а должна быть user_message: \
             только нода user_message даёт текст пользователя",
            entry, workflow.name, node.node_type
        ));
    }

    Ok(node)
}

/// Пост-обработка сериализованного YAML: добавляет 2-пробельный отступ для block sequence
/// (serde_yaml выводит `- item` на том же уровне, что и ключ, что неудобно читать).
///
/// Запускается итеративно до стабилизации, чтобы корректно обработать вложенные sequence.
///
/// Функция ПОЛНОСТЬЮ игнорирует содержимое block scalar (`|-`, `|`, `>-`, `>`):
/// serde_yaml всегда выводит его строго глубже ключа (indent ключа + 2), поэтому
/// любая строка на отступе > ключа внутри блока — это литеральное содержимое,
/// которое трогать нельзя. Блок закрывается, когда встречается строка на
/// отступе <= отступа ключа (sibling-ключ или родитель) — она уже не может быть
/// содержимым блока. Такое разделение однозначно и не ломает файл.
/// Добавляет переносы строк между полями первого уровня YAML
/// для визуального удобства чтения (поля не слипаются).
pub fn separate_top_level_fields(yaml: &str) -> String {
    let lines: Vec<&str> = yaml.lines().collect();
    let mut result = String::new();

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let is_top_level = !line.is_empty()
            && !line.starts_with(' ')
            && !line.starts_with('\t')
            && trimmed.contains(':');

        if i > 0 && is_top_level {
            result.push('\n');
        }

        result.push_str(line);
        result.push('\n');
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wf_from_yaml(yaml: &str) -> WorkflowDef {
        serde_yaml::from_str(yaml).expect("парсинг YAML")
    }

    // Гейты плана 01.11.26: рескан каталога не дублирует ERROR по тому же
    // пути и той же ошибке; новая ошибка по тому же пути логируется.
    #[test]
    fn workflow_error_dedup_logs_once_per_path_and_error() {
        let p = Path::new("ghost-призрак-тест.yaml");
        assert!(should_log_workflow_error(p, "битый YAML"));
        assert!(!should_log_workflow_error(p, "битый YAML"));
        assert!(should_log_workflow_error(p, "другая ошибка"));
    }

    /// Абсолютный путь боевого графа по относительному сегменту.
    /// Путь поднимается на уровень выше `src-tauri` (в корень проекта), поэтому
    /// строка должна жить дольше `Path` — возвращаем владение.
    fn graph_path(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("корень проекта")
            .join(rel)
    }

    /// Контракт точки входа для КАЖДОГО боевого графа из `agents/`.
    ///
    /// Проверяется по исходникам проекта, а не по копии в тесте: регрессия
    /// (потерянный `entry`, отвязанная нода-источник, экстрактор без входа)
    /// ломает граф в рантайме, а не в редакторе.
    const PRODUCTION_GRAPHS: &[&str] = &[
        "agents/psychotherapist/transitions/main_conversation_flow.yaml",
        "agents/psychotherapist_v2/transitions/main_flow.yaml",
        "agents/coder/transitions/analyst-team.yaml",
        "agents/coder/transitions/coding-team.yaml",
        "agents/research/transitions/search-specialist.yaml",
        "agents/image-gen/transitions/image-gen-flow.yaml",
        "agents/excel/transitions/excel-flow.yaml",
        "agents/refmod/transitions/refmod-flow.yaml",
        "agents/3d-gen/transitions/mesh-gen-flow.yaml",
        "agents/diagnostics/transitions/diagnostics-flow.yaml",
        "agents/tarot-master/transitions/tarot_master.yaml",
        "agents/astrologist/transitions/astrologist.yaml",
        "agents/video-editor/transitions/video-edit-flow.yaml",
    ];

    #[test]
    fn parses_agent_frame_fields_on_llm_worker() {
        let wf = wf_from_yaml(
            r#"
name: test
entry: user_input
nodes:
  - id: user_input
    type: user_message
  - id: worker
    type: llm_worker
    agent: test
    system_prompt_file: ../system_frame.md
    system_prompt_delivery: user_prefix
edges: []
"#,
        );
        let node = wf
            .nodes
            .iter()
            .find(|n| n.id == "worker")
            .expect("нода worker");
        assert_eq!(node.system_prompt_file.as_deref(), Some("../system_frame.md"));
        assert_eq!(
            node.system_prompt_delivery.as_deref(),
            Some("user_prefix")
        );
    }

    #[test]
    fn agent_frame_fields_absent_by_default() {
        let wf = wf_from_yaml(
            r#"
name: test
entry: user_input
nodes:
  - id: user_input
    type: user_message
  - id: worker
    type: llm_worker
    agent: test
edges: []
"#,
        );
        let node = wf
            .nodes
            .iter()
            .find(|n| n.id == "worker")
            .expect("нода worker");
        assert!(node.system_prompt_file.is_none());
        assert!(node.system_prompt_delivery.is_none());
    }

    #[test]
    fn parses_config_default_frame() {
        let wf = wf_from_yaml(
            r#"
name: test
config:
  default_system_prompt_file: ../system_frame.md
  default_system_prompt_delivery: user_prefix
entry: user_input
nodes:
  - id: user_input
    type: user_message
  - id: worker
    type: llm_worker
    agent: test
edges: []
"#,
        );
        let config = wf.config.as_ref().expect("config графа");
        assert_eq!(
            config.default_system_prompt_file.as_deref(),
            Some("../system_frame.md")
        );
        assert_eq!(
            config.default_system_prompt_delivery.as_deref(),
            Some("user_prefix")
        );
    }

    #[test]
    fn config_default_frame_fields_absent_by_default() {
        // Правило round-trip (Гейт G2, tasks/21.10.26): у графов без дефолта
        // поля нет и в файл оно НЕ дописывается при пересохранении.
        // Кейс 1: блока config вообще нет → config = None (валидное состояние).
        let wf = wf_from_yaml(
            r#"
name: test
entry: user_input
nodes:
  - id: user_input
    type: user_message
edges: []
"#,
        );
        assert!(wf.config.is_none());
        let serialized = serde_yaml::to_string(&wf).expect("сер");
        assert!(
            !serialized.contains("default_system_prompt"),
            "None-конфиг не должен создавать дефолты в YAML: {}",
            serialized
        );

        // Кейс 2: config есть (facts_file), но дефолтов нет — тоже не дописываются.
        let wf2 = wf_from_yaml(
            r#"
name: test
config:
  facts_file: facts.yaml
entry: user_input
nodes:
  - id: user_input
    type: user_message
edges: []
"#,
        );
        let config2 = wf2.config.as_ref().expect("config графа");
        assert!(config2.default_system_prompt_file.is_none());
        assert!(config2.default_system_prompt_delivery.is_none());
        let serialized = serde_yaml::to_string(&wf2).expect("сер");
        assert!(
            !serialized.contains("default_system_prompt"),
            "None-дефолты не должны попадать в YAML: {}",
            serialized
        );
    }

    /// Гейт G3 (tasks/21.10.26): боевой граф психотерапевта после чистки
    /// нодовых полей — фрейм объявлен один раз в `config`, а нодовые поля
    /// `llm_worker`-нод удалены. Нодовые поля у llm_worker отсутствуют,
    /// effective-пара собирается из дефолта (merge применяется движком
    /// ТОЛЬКО к llm_worker — единственный боевой вызов резолва в ветке
    /// `LlmWorker`, `nodes.rs`).
    #[test]
    fn production_graph_frame_resolved_from_config_default() {
        let path = graph_path("agents/psychotherapist/transitions/main_conversation_flow.yaml");
        let wf = parse_workflow_file(&path)
            .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));

        let config = wf.config.as_ref().expect("config боевого графа");
        assert_eq!(
            config.default_system_prompt_file.as_deref(),
            Some("../system_frame.md")
        );
        assert_eq!(
            config.default_system_prompt_delivery.as_deref(),
            Some("user_prefix")
        );

        // llm_worker: нодовые поля удалены, фрейм наследуется из дефолта.
        // (call_grounder и call_pattern_finder сняты с графа 02.11.2026, когда
        // типы этажей вычислялись кодом; с 18.12.2026 вектор выбирает
        // core_hypothesizer (`core_hypothesis.vector_1_id`), а нода
        // compute_pattern верифицирует гейты и раскладывает вектор на этажи
        // кейса. call_shadow_worker заменён распилом a0cc825 (06.12.2026) на
        // call_core_hypothesizer/call_core_immersion/call_core_driller —
        // тест обновлён 11.12.2026.)
        for node_id in [
            "call_validator",
            "call_collector",
            "call_soma_translator",
            "call_decomposer",
            "call_healer",
            "call_core_hypothesizer",
            "call_core_immersion",
            "call_core_driller",
            "call_request_helper",
            "call_synthesizer",
        ] {
            let node = wf
                .nodes
                .iter()
                .find(|n| n.id == node_id)
                .unwrap_or_else(|| panic!("нода {} не найдена", node_id));
            assert_eq!(
                node.node_type,
                NodeType::LlmWorker,
                "нода {} должна быть llm_worker",
                node_id
            );
            assert!(
                node.system_prompt_file.is_none()
                    && node.system_prompt_delivery.is_none(),
                "у ноды {} остались нодовые поля фрейма — SSOT нарушена",
                node_id
            );
            let effective =
                super::super::agent_frame::effective_frame(node, Some(config));
            assert_eq!(
                effective.file.as_deref(),
                Some("../system_frame.md"),
                "фрейм {} должен наследоваться из дефолта",
                node_id
            );
            assert_eq!(
                effective.delivery_raw.as_deref(),
                Some("user_prefix"),
                "слот {} должен наследоваться из дефолта",
                node_id
            );
        }

        // Факт-экстрактор — не llm_worker: дефолт к нему не применяется
        // (контракт резолва — только в ветке LlmWorker).
        let extractor = wf
            .nodes
            .iter()
            .find(|n| n.id == "extract_facts")
            .expect("нода extract_facts");
        assert!(
            extractor.node_type != NodeType::LlmWorker,
            "extract_facts должен оставаться не-llm_worker"
        );
    }

    #[test]
    fn production_graphs_declare_resolvable_entry() {
        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            assert!(path.exists(), "Файл графа не найден: {:?}", path);

            let wf = parse_workflow_file(&path)
                .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));

            let entry = resolve_entry(&wf)
                .unwrap_or_else(|e| panic!("Точка входа {:?} не разрешается: {}", path, e));
            assert_eq!(
                entry.node_type,
                NodeType::UserMessage,
                "Вход {:?} должен быть нодой-источником",
                path
            );

            assert!(
                wf.edges.iter().any(|e| e.from == entry.id),
                "Вход {:?} отключён: нет ни одного ребра из него",
                path
            );
        }
    }

    /// Гейт достижимости: в КАЖДОМ боевом графе все ноды должны быть
    /// достижимы из entry. Регрессия «потерянное ребро к тулу» (astrologist:
    /// find_jhd без ребра к check_jhd) оборвала бы ветку молча — пользователь
    /// не получил бы ответ, а граф выглядел бы рабочим.
    #[test]
    fn production_graphs_have_no_unreachable_nodes() {
        use crate::domain::workflow_engine::editor_fidelity::analyze_workflow_fidelity;
        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            assert!(path.exists(), "Файл графа не найден: {:?}", path);
            let source: serde_yaml::Value = serde_yaml::from_str(
                &std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("Чтение {:?} не удалось: {}", path, e)),
            )
            .unwrap_or_else(|e| panic!("YAML {:?} не парсится: {}", path, e));
            let wf: WorkflowDef = serde_yaml::from_value(source.clone())
                .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));
            let diagnostics = analyze_workflow_fidelity(&source, &wf).expect("анализ");
            let unreachable: Vec<&crate::domain::workflow_engine::editor_fidelity::GraphDiagnostic> =
                diagnostics
                    .iter()
                    .filter(|d| d.code == "NODE_UNREACHABLE_FROM_ENTRY")
                    .collect();
            assert!(
                unreachable.is_empty(),
                "{:?}: недостижимые из entry ноды (маршрут потерян): {}",
                path,
                unreachable
                    .iter()
                    .map(|d| format!("{} ({})", d.location, d.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
    }

    /// ГЕЙТ ССЫЛОК НА АГЕНТОВ во всех боевых графах.
    ///
    /// Исходный баг (26.11.2026): в установленной копии отвечал призрак
    /// `archive/shadow_worker.md`, а не `frontend/shadow_worker.md`. Причина —
    /// молчаливый резолв по `file_stem`. Теперь ссылка, которой нет, обязана
    /// падать, и этот тест падает ПЕРВЫМ: любая опечатка или забытая миграция
    /// в `agent:` / `fused_agent:` / `inject_response` видна на сборке, а не у
    /// пользователя. Проверяется ВСЕМИ тремя путями резолва — включая
    /// `inject_response`, который иначе тихо печатал бы «[Ответ не найден]».
    #[test]
    fn all_workflow_graph_agent_refs_resolve() {
        use crate::domain::agent_manager::load_agents;

        let agents_dir = workspace_root().join("agents");
        let agents = load_agents(&agents_dir).expect("агенты прочитаны");

        let mut checked = 0usize;
        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            let wf = parse_workflow_file(&path)
                .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));
            let team = wf.team.as_deref();
            assert!(
                team.is_some(),
                "{:?}: граф обязан лежать в agents/<team>/transitions/ — иначе ссылки \
                 резолвились бы глобально и призрак из другой папки снова стал бы кандидатом",
                path
            );

            for node in &wf.nodes {
                let mut refs: Vec<(&str, String)> = Vec::new();
                if let Some(a) = node.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
                    refs.push(("agent", a.to_string()));
                }
                let injected: Vec<String> = node
                    .inject_response
                    .as_ref()
                    .map(|refs| {
                        refs.iter()
                            .map(|a| a.trim())
                            .filter(|a| !a.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                for reference in injected {
                    refs.push(("inject_response", reference));
                }
                // `required:` (system_condition) и `inject_response_required` —
                // тоже ссылки на агентов: до 01.12.2026 первая не проверялась
                // вовсе, и 16 сломанных ссылок жили в боевых графах молча.
                for (field, list) in [
                    ("required", node.required.as_deref()),
                    (
                        "inject_response_required",
                        node.inject_response_required.as_deref(),
                    ),
                ] {
                    let Some(list) = list else { continue };
                    for reference in list
                        .iter()
                        .map(|a| a.trim())
                        .filter(|a| !a.is_empty())
                        .map(str::to_string)
                    {
                        refs.push((field, reference));
                    }
                }
                for (field, reference) in refs {
                    resolve_agent_in_workflow(&agents, &wf, &reference).unwrap_or_else(|e| {
                        panic!(
                            "{:?} нода '{}' поле {}: {}",
                            path, node.id, field, e
                        )
                    });
                    checked += 1;
                }
            }

            for group in &wf.groups {
                if let Some(a) = group
                    .fused_agent
                    .as_deref()
                    .map(str::trim)
                    .filter(|a| !a.is_empty())
                {
                    resolve_agent_in_workflow(&agents, &wf, a).unwrap_or_else(|e| {
                        panic!("{:?} группа '{}' fused_agent: {}", path, group.id, e)
                    });
                    checked += 1;
                }
            }
        }
        assert!(checked > 80, "проверено ссылок: {checked} — гейт смотрит не туда");
    }

    /// `reports.<ref>` / `report.<ref>` в полях нод — тожессылка на агента.
    ///
    /// Владелец бага 26.11.2026: `field: reports.soma_translator` (поле
    /// `switch`/`condition`) читает отчёт по строке автора. Строка автора —
    /// ровно то, что записано в `agent:` ноды, поэтому миграция обязана быть
    /// согласованной; рассинхрон давал бы «отчёт не найден» в рантайме.
    #[test]
    fn workflow_report_references_match_agent_refs() {
        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            let wf = parse_workflow_file(&path)
                .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));
            let declared: std::collections::HashSet<&str> = wf
                .nodes
                .iter()
                .filter_map(|n| n.agent.as_deref().map(str::trim))
                .collect();

            for node in &wf.nodes {
                let Some(field) = node.field.as_deref() else { continue };
                for prefix in ["reports.", "report."] {
                    let Some(rest) = field.strip_prefix(prefix) else { continue };
                    // Поле может быть путём (`reports.x.pattern_type`) — берём агента.
                    let reference = rest.split('.').next().unwrap_or(rest);
                    assert!(
                        declared.contains(reference),
                        "{:?} нода '{}': поле '{}' читает отчёт '{}', а такого `agent:` в графе \
                         нет — автор сообщения не совпадёт и отчёт будет 'не найден'",
                        path,
                        node.id,
                        field,
                        reference
                    );
                }
            }
        }
    }

    #[test]
    fn production_graphs_feed_entry_into_fact_extractor() {
        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            let wf = parse_workflow_file(&path).expect("парсинг YAML");
            let entry_id = resolve_entry(&wf).expect("entry").id.clone();

            for node in &wf.nodes {
                if node.node_type != NodeType::LlmFactExtractor {
                    continue;
                }
                let input = node.input.as_deref().unwrap_or("");
                assert!(
                    input.contains(&format!("{{{{ nodes.{}.output.text }}}}", entry_id)),
                    "Экстрактор {:?} в {:?} не читает ноду входа: {:?}",
                    node.id,
                    path,
                    input
                );
            }
        }
    }

    /// ГЕЙТ ФОРМЫ МАКРО-НОДЫ на настоящем боевом графе.
    ///
    /// `group_1` — цепочка `call_decomposer → call_synthesizer`: один вход,
    /// один выход, только LLM-ноды. Роутер `check_triage_complexity` вынесен из
    /// группы наружу именно потому, что макро-вызов не умеет ветвиться.
    /// Тест фиксирует оба конца: роутер не вернётся в группу, и форма группы
    /// останется макро-узлом.
    #[test]
    fn production_group_is_a_macro_chain_without_a_router_inside() {
        let path = graph_path("agents/psychotherapist/transitions/main_conversation_flow.yaml");
        let wf = parse_workflow_file(&path)
            .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));
        assert!(
            !wf.groups.is_empty(),
            "в боевом графе нет ни одной группы — гейт проверяет не то"
        );

        for group in &wf.groups {
            let id = group.id.trim();
            let members: Vec<&str> = crate::domain::workflow_engine::groups::nodes_of_group(&wf, id)
                .iter()
                .map(|n| n.id.as_str())
                .collect();
            assert!(
                !members.is_empty(),
                "группа '{}' без нод — рамка пустая",
                id
            );
            let routers: Vec<&str> =
                crate::domain::workflow_engine::groups::routers_of_group(&wf, id)
                    .iter()
                    .map(|n| n.id.as_str())
                    .collect();
            assert!(
                routers.is_empty(),
                "{:?}: роутер {:?} снова внутри группы '{}' — её нельзя выполнить одним \
                 вызовом (Fused станет дороже Detailed)",
                path,
                routers,
                id
            );
            crate::domain::workflow_engine::groups::ensure_macro_possible(&wf, group)
                .unwrap_or_else(|e| panic!("{:?}: группа '{}' не имеет формы макро-узла: {}", path, id, e));
        }

        // Роутер остался в графе — просто ВНЕ группы, и он выполняется до неё.
        assert!(
            wf.nodes
                .iter()
                .any(|n| n.id == "check_triage_complexity" && n.group.is_none()),
            "роутер должен остаться в графе вне группы"
        );
    }

    /// Диагностика потери внешних инжектов при включении Fused.
    ///
    /// История: раньше боевой граф психотерапевта реально нес это
    /// ограничение — нода группы внедряла отчёт `soma_translator`,
    /// производимого ВНЕ группы, и тест проверял граф «как есть».
    /// v26.11.9 (9b55b00) вылечила граф: `soma_translator` убран из
    /// `inject_response` ноды группы `call_synthesizer` (исправление
    /// «ухода в абстракции»). Механизм диагностики при этом обязан жить:
    /// автор, включивший Fused на графе с внешним инжектом, обязан узнать
    /// о потере ДО запуска, поэтому премиса воссоздаётся здесь
    /// синтетически (боевой граф + временный внешний инжект), а заодно
    /// гейтится, что боевой граф БЕЗ мутации диагностики не даёт.
    #[test]
    fn production_group_reports_lost_external_injects() {
        use crate::domain::workflow_engine::editor_fidelity::analyze_workflow_fidelity;

        let path = graph_path("agents/psychotherapist/transitions/main_conversation_flow.yaml");
        let content = std::fs::read_to_string(&path).expect("чтение YAML");
        let source: serde_yaml::Value = serde_yaml::from_str(&content).expect("YAML");

        // Искусственная fused_instruction на всех группах: диагностика потери
        // инжектов работает только при включённой инструкции (ветка Some(text)).
        let mut with_instruction = source.clone();
        if let Some(seq) = with_instruction
            .get_mut("groups")
            .and_then(|g| g.as_sequence_mut())
        {
            for item in seq.iter_mut() {
                if let Some(map) = item.as_mapping_mut() {
                    map.insert(
                        serde_yaml::Value::String("fused_instruction".into()),
                        serde_yaml::Value::String("Сделай всё.".into()),
                    );
                }
            }
        }

        // 1) Боевой граф «как есть»: с v26.11.9 (9b55b00) группа не внедряет
        //    отчётов агентов извне группы — диагностика обязана молчать.
        let wf_as_is: WorkflowDef =
            serde_yaml::from_value(with_instruction.clone()).expect("workflow");
        let diagnostics =
            analyze_workflow_fidelity(&with_instruction, &wf_as_is).expect("анализ");
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == "GROUP_FUSED_INJECT_LOST"),
            "боевой граф после v26.11.9 не несёт потерянных инжектов, но диагностика \
             сработала: {:?}",
            diagnostics.iter().map(|d| d.code.as_str()).collect::<Vec<_>>()
        );

        // 2) Премиса старого ограничения воссоздаётся: ноде группы
        //    (call_synthesizer) возвращаем внедрение отчёта `soma_translator`,
        //    производимого ВНЕ группы (состояние графа до v26.11.9). В FUSED
        //    склеенный вызов получает историю без thought-сообщений, поэтому
        //    отчёт до модели не дойдёт — автор обязан узнать об этом ДО
        //    включения Fused, что и гарантирует диагностика.
        let mut mutated = with_instruction.clone();
        if let Some(seq) = mutated.get_mut("nodes").and_then(|n| n.as_sequence_mut()) {
            for item in seq.iter_mut() {
                let is_target = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|id| id == "call_synthesizer")
                    .unwrap_or(false);
                if is_target {
                    if let Some(map) = item.as_mapping_mut() {
                        map.insert(
                            serde_yaml::Value::String("inject_response".into()),
                            serde_yaml::Value::Sequence(vec![
                                serde_yaml::Value::String("decomposer".into()),
                                serde_yaml::Value::String("soma_translator".into()),
                            ]),
                        );
                    }
                }
            }
        }
        let wf_mutated: WorkflowDef = serde_yaml::from_value(mutated.clone()).expect("workflow");
        let diagnostics =
            analyze_workflow_fidelity(&mutated, &wf_mutated).expect("анализ");
        let lost: Vec<&str> = diagnostics
            .iter()
            .filter(|d| d.code == "GROUP_FUSED_INJECT_LOST")
            .map(|d| d.message.as_str())
            .collect();
        assert!(
            !lost.is_empty(),
            "потеря внешнего отчёта не диагностирована — автор включит Fused и получит \
             другой ответ, не зная почему. Диагностики: {:?}",
            diagnostics.iter().map(|d| d.code.as_str()).collect::<Vec<_>>()
        );
        assert!(
            lost[0].contains("soma_translator"),
            "диагностика не называет потерянный отчёт: {}",
            lost[0]
        );
    }

    /// Все боевые группы, объявленные схлопываемыми, обязаны иметь форму макро-узла.
    ///
    /// Это гейт «Fused не может оказаться дороже Detailed»: любая группа из
    /// `agents/` обязана быть сворачиваема безоговорочно.
    #[test]
    fn every_production_group_is_macro_shaped_or_explicitly_not_fusable() {
        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            let wf = parse_workflow_file(&path)
                .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));
            for group in &wf.groups {
                let instruction = group.fused_instruction.as_deref().unwrap_or("").trim();
                if instruction.is_empty() {
                    continue; // рамка без инструкции в Fused не участвует
                }
                assert!(
                    crate::domain::workflow_engine::groups::ensure_macro_possible(&wf, group)
                        .is_ok(),
                    "{:?}: группа '{}' объявлена схлопываемой, но не имеет формы макро-узла",
                    path,
                    group.id
                );
            }
        }
    }

    #[test]
    fn production_graphs_pass_editor_fidelity_without_entry_diagnostics() {
        use crate::domain::workflow_engine::editor_fidelity::analyze_workflow_fidelity;

        for rel in PRODUCTION_GRAPHS {
            let path = graph_path(rel);
            let content = std::fs::read_to_string(&path).expect("чтение YAML");
            let source: serde_yaml::Value = serde_yaml::from_str(&content).expect("YAML");
            let wf: WorkflowDef = serde_yaml::from_value(source.clone()).expect("workflow");

            let diagnostics = analyze_workflow_fidelity(&source, &wf).expect("анализ");
            let entry_problems: Vec<&str> = diagnostics
                .iter()
                .map(|d| d.code.as_str())
                .filter(|code| {
                    code.starts_with("ENTRY_")
                        || *code == "USER_MESSAGE_NOT_ENTRY"
                        || *code == "TEMPLATE_NODE_REF_MISSING"
                })
                .collect();
            assert!(
                entry_problems.is_empty(),
                "{:?}: диагностика точки входа/шаблонов: {:?}",
                path,
                entry_problems
            );
        }
    }

    #[test]
fn resolve_entry_returns_declared_node() {
        let wf = wf_from_yaml(
            r#"
name: test
entry: user_input
nodes:
  - id: user_input
    type: user_message
  - id: extractor
    type: llm_fact_extractor
edges:
  - from: user_input
    to: extractor
"#,
        );

        let entry = resolve_entry(&wf).expect("вход обязан разрешиться");
        assert_eq!(entry.id, "user_input");
        assert_eq!(entry.node_type, NodeType::UserMessage);
    }

    #[test]
    fn resolve_entry_ignores_node_order() {
        // Точка входа — объявление, а не позиция: перестановка нод в YAML
        // не должна менять старт (ровно тот дефект, который чинится).
        let yaml = r#"
name: test
entry: user_input
nodes:
  - id: {FIRST}
    type: {FIRST_TYPE}
  - id: user_input
    type: user_message
edges: []
"#;
        let a = wf_from_yaml(
            &yaml
                .replace("{FIRST}", "extractor")
                .replace("{FIRST_TYPE}", "llm_fact_extractor"),
        );
        let b = wf_from_yaml(
            &yaml
                .replace("{FIRST}", "user_input")
                .replace("{FIRST_TYPE}", "user_message"),
        );

        assert_eq!(resolve_entry(&a).unwrap().id, "user_input");
        assert_eq!(resolve_entry(&b).unwrap().id, "user_input");
    }

    #[test]
    fn resolve_entry_rejects_missing_field() {
        let wf = wf_from_yaml(
            r#"
name: test
nodes:
  - id: extractor
    type: llm_fact_extractor
edges: []
"#,
        );

        let err = resolve_entry(&wf).expect_err("без entry — ошибка, не откат на nodes[0]");
        assert!(err.contains("не объявлена точка входа"), "{}", err);
    }

    #[test]
    fn resolve_entry_rejects_blank_field() {
        let wf = wf_from_yaml(
            r#"
name: test
entry: "   "
nodes:
  - id: extractor
    type: llm_fact_extractor
edges: []
"#,
        );

        assert!(resolve_entry(&wf).is_err());
    }

    #[test]
    fn resolve_entry_rejects_dangling_target() {
        let wf = wf_from_yaml(
            r#"
name: test
entry: nowhere
nodes:
  - id: user_input
    type: user_message
edges: []
"#,
        );

        let err = resolve_entry(&wf).expect_err("битая ссылка — ошибка");
        assert!(err.contains("не существует среди nodes[].id"), "{}", err);
    }

    #[test]
    fn resolve_entry_rejects_non_user_message_target() {
        // Редактор раньше позволял назначить входом любую ноду, и такой файл
        // молча загружался: движок стартовал с `llm_worker`, нода
        // `user_message` не выполнялась, и `{{ nodes.user_message.output.text }}`
        // уезжал в промпт дословно. Теперь такое состояние невозможно.
        let wf = wf_from_yaml(
            r#"
name: test
entry: worker
nodes:
  - id: worker
    type: llm_worker
    agent: som
  - id: user_input
    type: user_message
edges:
  - from: worker
    to: user_input
"#,
        );

        let err = resolve_entry(&wf).expect_err("вход не user_message — ошибка загрузки");
        assert!(
            err.contains("должна быть user_message"),
            "ошибка должна называть требование: {}",
            err
        );
        assert!(err.contains("worker"), "ошибка должна называть ноду: {}", err);
    }

    #[test]
    fn entry_survives_yaml_roundtrip() {
        let wf = wf_from_yaml(
            r#"
name: test
entry: user_input
nodes:
  - id: user_input
    type: user_message
edges: []
"#,
        );

        let out = separate_top_level_fields(&serde_yaml::to_string(&wf).expect("ser"));
        let wf2: WorkflowDef = serde_yaml::from_str(&out).expect("round-trip");
        assert_eq!(wf2.entry.as_deref(), Some("user_input"));
        assert_eq!(resolve_entry(&wf2).unwrap().id, "user_input");
    }

    /// `visible` графа — часть контракта редактора, а не украшение: поле обязано
    /// переживать round-trip, иначе сохранение из визуального редактора вернуло бы
    /// скрытый граф в каталог «Доступные агенты».
    ///
    /// Вторая половина теста не менее важна: у графа БЕЗ поля `visible` оно не должно
    /// появиться в YAML — иначе первое сохранение дописало бы `visible: true` во все
    /// файлы и утопило настоящие изменения в диффе.
    #[test]
    fn visible_round_trips_and_is_omitted_when_true() {
        let hidden: WorkflowDef = serde_yaml::from_str(
            r#"
name: hidden_graph
visible: false
entry: user_input
nodes:
  - id: user_input
    type: user_message
edges: []
"#,
        )
        .expect("парсинг графа со скрытием");
        assert!(!hidden.visible, "visible: false обязан читаться из YAML");

        let out = separate_top_level_fields(&serde_yaml::to_string(&hidden).expect("ser"));
        assert!(
            out.contains("visible: false"),
            "скрытие обязано сохраниться в YAML, получено:\n{}",
            out
        );
        let rehidden: WorkflowDef = serde_yaml::from_str(&out).expect("round-trip");
        assert!(!rehidden.visible, "после round-trip граф остаётся скрытым");

        let plain: WorkflowDef = serde_yaml::from_str(
            r#"
name: plain_graph
entry: user_input
nodes:
  - id: user_input
    type: user_message
edges: []
"#,
        )
        .expect("парсинг графа без поля");
        assert!(plain.visible, "без поля visible граф виден");

        let plain_out = separate_top_level_fields(&serde_yaml::to_string(&plain).expect("ser"));
        assert!(
            !plain_out.contains("visible"),
            "поле visible не должно дописываться в граф, где его не было, получено:\n{}",
            plain_out
        );
    }

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .to_path_buf()
    }
    /// Реальные файлы данных из `agents/`: ни один не является графом.
    /// Проверяем по исходникам проекта — копий критериев в тесте не создаём.
    const DATA_FILES: &[&str] = &[
        "coder/transitions/facts.yaml",
        "image-gen/transitions/facts.yaml",
        "psychotherapist/transitions/facts.yaml",
        "research/transitions/facts.yaml",
        "psychotherapist/database/element_validation_rules.yaml",
    ];

    /// Регрессия: файл данных не должен попадать в загрузку графов и не должен
    /// порождать ошибку. Именно эти файлы давали 20 ложных `[ERROR]
    /// [workflow_engine] Ошибка загрузки ... missing field 'name'` в логе.
    #[test]
    fn data_files_are_not_graphs_and_are_not_errors() {
        let agents_dir = workspace_root().join("agents");
        for rel in DATA_FILES {
            let path = agents_dir.join(rel);
            assert!(path.exists(), "файл данных не найден: {}", path.display());
            match discover_workflow_file(&path) {
                Ok(None) => {}
                Ok(Some(_)) => panic!(
                    "{} — файл данных, а не граф: load_workflows не должен его считать графом",
                    rel
                ),
                Err(e) => panic!(
                    "{} — файл данных не должен давать ошибку загрузки: {}",
                    rel, e
                ),
            }
        }
    }

    /// Контрпример к текстовой эвристике: `element_validation_rules.yaml`
    /// СОДЕРЖИТ вложенные поля `name:` (`name: "Сопротивление"`), но не имеет
    /// `nodes:`. Признак «есть name → это граф» здесь дал бы ложное срабатывание.
    #[test]
    fn nested_name_does_not_make_a_data_file_a_graph() {
        let path = workspace_root()
            .join("agents/psychotherapist/database/element_validation_rules.yaml");
        let source = read_yaml_source(&path).expect("валидный YAML");
        let first_element_name = source
            .get("elements")
            .and_then(|elements| elements.get(1))
            .and_then(|element| element.get("name"))
            .and_then(|name| name.as_str());
        assert_eq!(
            first_element_name,
            Some("Сопротивление"),
            "фикстура изменилась: вложенное name не найдено"
        );
        assert!(
            !declares_graph(&source),
            "вложенное `name:` не должно объявлять файл графом"
        );
    }

    /// Настоящий граф обязан распознаваться как граф и грузиться.
    ///
    /// На 17.11.26 в `agents/` живёт 13 графов (день добавил mesh-gen-flow —
    /// агент 3d-gen, plugin-mesh-engine/trellis.cpp). На 10.11.26 было 12
    /// (video-edit-flow). 28.12.26 добавлен 14-й — `main_flow`
    /// (`agents/psychotherapist_v2/`, нативные тулы psycho_v2_*). Вариант
    /// психотерапевта из `experiments/` удалён коммитом `83e37f9` вместе с
    /// нодой System-1.
    #[test]
    fn real_graphs_are_still_discovered() {
        let agents_dir = workspace_root().join("agents");
        let mut stems: Vec<String> = load_workflows(&agents_dir)
            .expect("загрузка графов")
            .iter()
            .map(|wf| wf.file_stem.clone())
            .collect();
        stems.sort();
        assert_eq!(
            stems,
            [
                "analyst-team",
                "astrologist",
                "coding-team",
                "diagnostics-flow",
                "excel-flow",
                "image-gen-flow",
                "main_conversation_flow",
                "main_flow",
                "mesh-gen-flow",
                "refmod-flow",
                "search-specialist",
                "tarot_master",
                "video-edit-flow",
                "video-gen-flow",
            ],
            "фильтр не должен терять или подменять реальные графы"
        );
    }

    /// Сломанный граф — честная ошибка, а не тишина: файл объявил себя графом
    /// секцией `nodes:`, но не проходит контракт `WorkflowDef` (забыт `name` —
    /// ровно тот случай, который раньше давал `missing field 'name'` в логе).
    #[test]
    fn broken_graph_is_reported_not_swallowed() {
        let broken = r#"
nodes:
  - id: start
    type: llm_worker
edges: []
"#;
        let source: serde_yaml::Value = serde_yaml::from_str(broken).expect("валидный YAML");
        assert!(declares_graph(&source), "файл объявляет себя графом");
        let error = into_workflow(source, Path::new("broken.yaml")).expect_err("граф сломан");
        assert!(
            error.contains("broken.yaml"),
            "в ошибке нет пути к файлу: {}",
            error
        );
        assert!(
            error.contains("name"),
            "в ошибке нет указания на отсутствующее поле: {}",
            error
        );
    }

    /// Корень не-маппинг (например, YAML-последовательность) — тоже не граф,
    /// и это не ошибка загрузки.
    #[test]
    fn non_mapping_root_is_not_a_graph() {
        let source: serde_yaml::Value = serde_yaml::from_str("- один\n- два\n").expect("YAML");
        assert!(!declares_graph(&source));
    }

    /// Сентинел END удалён из формата: граф с ребром `to: END` загрузчик
    /// отказывается грузить с точной локацией и инструкцией (паттерн
    /// невалидного `entry` — сломанный граф не должен выглядеть рабочим).
    #[test]
    fn end_sentinel_edge_is_rejected_by_loader() {
        let yaml = r#"
name: Legacy Graph
nodes:
  - id: start
    type: llm_worker
edges:
  - from: start
    to: END
"#;
        let source: serde_yaml::Value = serde_yaml::from_str(yaml).expect("валидный YAML");
        let error =
            into_workflow(source, Path::new("legacy.yaml")).expect_err("сентинел END запрещён");
        assert!(
            error.contains("Legacy Graph"),
            "нет привязки к графу в ошибке: {}",
            error
        );
        assert!(
            error.contains("edges[0]"),
            "нет точной локации ребра: {}",
            error
        );
        assert!(error.contains("END"), "нет имени сентинела: {}", error);
        assert!(
            error.contains("отсутствие исходящих рёбер"),
            "нет инструкции «конец ветки = отсутствие исходящих рёбер»: {}",
            error
        );
    }

    /// `__END__` — легаси-форма сентинела, гейт ловит и её.
    #[test]
    fn end_sentinel_legacy_form_is_rejected_too() {
        let yaml = r#"
name: Legacy Graph
nodes:
  - id: start
    type: llm_worker
edges:
  - from: start
    to: __END__
"#;
        let source: serde_yaml::Value = serde_yaml::from_str(yaml).expect("валидный YAML");
        let error =
            into_workflow(source, Path::new("legacy.yaml")).expect_err("сентинел END запрещён");
        assert!(error.contains("edges[0]"), "нет локации ребра: {}", error);
    }

    /// END в полях маршрутизации ноды — тот же отказ с локацией поля.
    #[test]
    fn end_sentinel_in_routing_field_is_rejected() {
        let yaml = r#"
name: Legacy Graph
nodes:
  - id: start
    type: llm_worker
  - id: check
    type: condition_check
    input_object: "{{ nodes.start.output }}"
    field: ready
    true_to: END
edges:
  - from: start
    to: check
"#;
        let source: serde_yaml::Value = serde_yaml::from_str(yaml).expect("валидный YAML");
        let error =
            into_workflow(source, Path::new("legacy.yaml")).expect_err("сентинел END запрещён");
        assert!(
            error.contains("nodes[id=check].true_to"),
            "нет локации поля маршрутизации: {}",
            error
        );
    }

    /// cases_priority[].to: END — гейт проверяет и приоритетные маршруты.
    #[test]
    fn end_sentinel_in_cases_priority_is_rejected() {
        let yaml = r#"
name: Legacy Graph
nodes:
  - id: start
    type: llm_worker
  - id: route
    type: switch
    input_object: "{{ nodes.start.output }}"
    cases_priority:
      - key: ready
        to: END
edges:
  - from: start
    to: route
"#;
        let source: serde_yaml::Value = serde_yaml::from_str(yaml).expect("валидный YAML");
        let error =
            into_workflow(source, Path::new("legacy.yaml")).expect_err("сентинел END запрещён");
        assert!(
            error.contains("nodes[id=route].cases_priority[0].to"),
            "нет локации cases_priority: {}",
            error
        );
    }

    /// `deserialize_cases_priority` строгий: битый кейс — отказ загрузки с
    /// местом, а не тихо выброшенная ветка маршрута (незакавыченный `key: true`
    /// раньше исчезал из графа, и тот выглядел рабочим).
    #[test]
    fn cases_priority_broken_case_fails_the_load_with_location() {
        /// Первая строка `cases` получает отступ поля ноды, остальные — уже с ним.
        fn workflow(cases: &str) -> String {
            let cases = format!("    {cases}");
            [
                "name: Broken",
                "nodes:",
                "  - id: start",
                "    type: llm_worker",
                "  - id: route",
                "    type: switch",
                "    input_object: \"{{ nodes.start.output }}\"",
                cases.as_str(),
                "    default: start",
                "edges:",
                "  - from: start",
                "    to: route",
                "",
            ]
            .join("\n")
        }

        fn load_error(cases: &str) -> String {
            let source: serde_yaml::Value =
                serde_yaml::from_str(&workflow(cases)).expect("валидный YAML");
            into_workflow(source, Path::new("broken.yaml"))
                .expect_err("битый cases_priority обязан ломать загрузку")
        }

        let broken = [
            (
                "cases_priority:\n      - key: true\n        to: start",
                "cases_priority[0].key",
            ),
            (
                "cases_priority:\n      - key: 5\n        to: start",
                "cases_priority[0].key",
            ),
            (
                "cases_priority:\n      - key: ready\n        to: 7",
                "cases_priority[0].to",
            ),
            (
                "cases_priority:\n      - key: ready\n        to: null",
                "cases_priority[0].to",
            ),
            ("cases_priority:\n      - key: ready", "cases_priority[0].to"),
            ("cases_priority:\n      - ready", "cases_priority[0]"),
            (
                "cases_priority:\n      ready: start\n      later:\n        - a\n        - b",
                "cases_priority[later].to",
            ),
            ("cases_priority: ready", "cases_priority"),
        ];
        for (cases, location) in broken {
            let error = load_error(cases);
            assert!(
                error.contains(location),
                "нет места {location} в ошибке: {error}"
            );
        }

        // Обе рабочие формы читаются одинаково; пустое поле — «нет кейсов».
        let list = "cases_priority:\n      - key: a\n        to: first\n      - key: b\n        to: second";
        let map = "cases_priority:\n      a: first\n      b: second";
        let expected = Some(vec![
            PriorityCase {
                key: "a".into(),
                to: "first".into(),
            },
            PriorityCase {
                key: "b".into(),
                to: "second".into(),
            },
        ]);
        for cases in [list, map] {
            let wf: WorkflowDef =
                serde_yaml::from_str(&workflow(cases)).expect("рабочие формы читаются");
            let route = wf.nodes.iter().find(|n| n.id == "route").expect("нода route");
            assert_eq!(route.cases_priority, expected, "форма: {cases}");
        }
        let wf: WorkflowDef =
            serde_yaml::from_str(&workflow("cases_priority:")).expect("пустое поле читается");
        assert_eq!(wf.nodes[1].cases_priority, None);
    }

    #[test]
    fn test_cycle_fields_roundtrip() {
        // max_visits (на узле) и max_steps (в config) должны переживать
        // конвейер save_workflow: to_string -> separate_top_level_fields -> parse.
        let yaml = r#"
name: Cycle Graph
config:
  max_steps: 50
nodes:
  - id: draft
    type: llm_worker
    agent: web_researcher
    task: "Исследуй вопрос"
    max_visits: 3
  - id: eval
    type: llm_worker
    agent: answer_evaluator
    task: "Оцени черновик"
edges:
  - from: draft
    to: eval
"#;
        let wf: WorkflowDef = serde_yaml::from_str(yaml).expect("парсинг YAML");

        let max_steps = wf.config.as_ref().and_then(|c| c.max_steps);
        assert_eq!(max_steps, Some(50), "config.max_steps должен прочитаться");

        let draft = wf.nodes.iter().find(|n| n.id == "draft").unwrap();
        assert_eq!(draft.max_visits, Some(3), "max_visits должен прочитаться");

        // Round-trip через надёжный конвейер save_workflow
        let serialized = serde_yaml::to_string(&wf).expect("ser");
        let out = separate_top_level_fields(&serialized);
        let wf2: WorkflowDef =
            serde_yaml::from_str(&out).expect("❌ Сгенерированный YAML с cycle-полями невалиден!");
        assert_eq!(wf2.config.as_ref().and_then(|c| c.max_steps), Some(50));
        let draft2 = wf2.nodes.iter().find(|n| n.id == "draft").unwrap();
        assert_eq!(
            draft2.max_visits,
            Some(3),
            "max_visits потерян после round-trip"
        );

        // Никакого null/[] мусора в выводе
        let null_count = out.matches(": null").count();
        assert_eq!(null_count, 0, "В сериализованном YAML есть null поля!");
        assert!(out.contains("max_visits: 3"), "max_visits не попал в YAML");
        assert!(out.contains("max_steps: 50"), "max_steps не попал в YAML");
    }

    #[test]
    fn test_write_scope_fields_roundtrip() {
        // write_root / write_outside должны парситься и переживать save-конвейер.
        let yaml = r#"
name: Analyst
config:
  write_root: workspace
  write_outside: deny
nodes:
  - id: extract_facts
    type: llm_fact_extractor
edges: []
"#;
        let wf: WorkflowDef = serde_yaml::from_str(yaml).expect("парсинг YAML");
        let cfg = wf.config.as_ref().expect("config");
        assert_eq!(cfg.write_root.as_deref(), Some("workspace"));
        assert_eq!(cfg.write_outside.as_deref(), Some("deny"));

        let (root, outside) = cfg.write_scope(Path::new("C:/proj"));
        assert_eq!(root, PathBuf::from("C:/proj/.agents_workspace"));
        assert_eq!(outside, crate::infra::WriteOutside::Deny);

        let serialized = serde_yaml::to_string(&wf).expect("ser");
        let out = separate_top_level_fields(&serialized);
        let wf2: WorkflowDef = serde_yaml::from_str(&out).expect("round-trip YAML");
        let cfg2 = wf2.config.as_ref().expect("config2");
        assert_eq!(cfg2.write_root.as_deref(), Some("workspace"));
        assert_eq!(cfg2.write_outside.as_deref(), Some("deny"));
    }

    #[test]
    fn test_write_scope_defaults_to_workdir_prompt() {
        let cfg = WorkflowConfig::default();
        let (root, outside) = cfg.write_scope(Path::new("C:/proj"));
        assert_eq!(root, PathBuf::from("C:/proj"));
        assert_eq!(outside, crate::infra::WriteOutside::Prompt);
    }

    #[test]
    fn test_parse_analyst_and_coder_workflows() {
        let analyst = parse_workflow_file(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/coder/transitions/analyst-team.yaml"
        )))
        .expect("Аналитик кода: парсинг не удался");
        assert_eq!(analyst.name, "Аналитик кода");
        let cfg = analyst.config.as_ref().expect("analyst config");
        assert_eq!(
            cfg.write_scope(Path::new("C:/proj")).0,
            PathBuf::from("C:/proj/.agents_workspace")
        );
        assert_eq!(
            cfg.write_scope(Path::new("C:/proj")).1,
            crate::infra::WriteOutside::Deny
        );

        let coder = parse_workflow_file(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/coder/transitions/coding-team.yaml"
        )))
        .expect("Кодер: парсинг не удался");
        assert_eq!(coder.name, "Кодер");
        let ccfg = coder.config.as_ref().expect("coder config");
        assert_eq!(
            ccfg.write_scope(Path::new("C:/proj")).0,
            PathBuf::from("C:/proj")
        );
        assert_eq!(
            ccfg.write_scope(Path::new("C:/proj")).1,
            crate::infra::WriteOutside::Prompt
        );
    }

    #[test]
    fn test_parse_search_specialist_workflow() {
        // Research-граф с оценщиком ответа: extract_facts → route →
        // call_web (thought) → eval_answer → check_eval (switch) →
        // improve_web (thought) → eval_again → check_eval2 →
        // final_web (aggregate_and_output) | honest_fail (message).
        // Deep-ветка инлайн (бывший deep_research.yaml): decompose_topic →
        // call_sub1..3 → compile_research → eval_deep → improve_deep → ...
        // Маршрут: call_quick / call_docs / decompose_topic / call_web.
        let path_str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/research/transitions/search-specialist.yaml"
        );
        let path = Path::new(path_str);
        assert!(path.exists(), "Файл не найден: {:?}", path);
        let wf = parse_workflow_file(path).expect("Парсинг YAML не удался");
        assert_eq!(wf.name, "Поисковый специалист");

        let get = |id: &str| {
            wf.nodes
                .iter()
                .find(|n| n.id == id)
                .unwrap_or_else(|| panic!("узел {} не найден", id))
        };

        let call_web = get("call_web");
        assert_eq!(call_web.output_type.as_deref(), Some("backend"));

        let eval = get("eval_answer");
        assert_eq!(eval.agent.as_deref(), Some("backend/answer_evaluator"));

        let check = get("check_eval");
        assert_eq!(check.node_type, NodeType::Switch);
        assert_eq!(
            check.input_object.as_deref(),
            Some("{{ nodes.eval_answer.output.result }}")
        );
        let cases = check.cases_priority.as_ref().unwrap();
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].key, "pass");
        assert_eq!(cases[0].to, "final_web");
        assert_eq!(check.default.as_deref(), Some("improve_web"));

        let improve = get("improve_web");
        assert_eq!(improve.agent.as_deref(), Some("backend/web_researcher"));
        assert_eq!(improve.output_type.as_deref(), Some("backend"));

        let eval_again = get("eval_again");
        assert_eq!(eval_again.agent.as_deref(), Some("backend/answer_evaluator"));

        let check2 = get("check_eval2");
        assert_eq!(check2.node_type, NodeType::Switch);
        assert_eq!(
            check2.input_object.as_deref(),
            Some("{{ nodes.eval_again.output.result }}")
        );
        let cases2 = check2.cases_priority.as_ref().unwrap();
        assert_eq!(cases2.len(), 1);
        assert_eq!(cases2[0].key, "pass");
        assert_eq!(cases2[0].to, "final_web");
        assert_eq!(check2.default.as_deref(), Some("honest_fail"));

        let honest = get("honest_fail");
        assert_eq!(honest.agent.as_deref(), Some("backend/web_researcher"));
        assert_eq!(honest.output_type.as_deref(), Some("frontend"));

        let route = get("route");
        assert_eq!(route.node_type, NodeType::Switch);
        let route_cases = route.cases_priority.as_ref().unwrap();
        assert!(route_cases
            .iter()
            .any(|c| c.key == "has_known_source" && c.to == "call_quick"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "needs_docs" && c.to == "call_docs"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "needs_deep_research" && c.to == "decompose_topic"));
        assert_eq!(route.default.as_deref(), Some("call_web"));

        // Deep-ветка инлайн (бывший deep_research.yaml): decompose → 3 подтемы → compile.
        let dec = get("decompose_topic");
        assert_eq!(dec.node_type, NodeType::LlmWorker);
        assert_eq!(dec.agent.as_deref(), Some("backend/topic_decomposer"));
        assert_eq!(dec.output_type.as_deref(), Some("backend"));

        for i in 1..=3 {
            let sub = get(&format!("call_sub{}", i));
            assert_eq!(sub.agent.as_deref(), Some("backend/web_researcher"));
            assert_eq!(sub.output_type.as_deref(), Some("backend"));
            assert!(
                sub.task
                    .as_deref()
                    .unwrap_or("")
                    .contains("nodes.decompose_topic.output.result"),
                "задача call_sub{} должна ссылаться на список подтем",
                i
            );
        }

        let comp = get("compile_research");
        assert_eq!(comp.agent.as_deref(), Some("backend/research_compiler"));
        assert_eq!(
            comp.output_type.as_deref(),
            Some("backend"),
            "compile_research не терминальный — дальше оценщик"
        );
        let comp_task = comp.task.as_deref().unwrap_or("");
        assert!(comp_task.contains("nodes.call_sub1.output.result"));
        assert!(comp_task.contains("nodes.call_sub3.output.result"));

        // Deep-цикл оценки качества
        let eval_deep = get("eval_deep");
        assert_eq!(eval_deep.agent.as_deref(), Some("backend/answer_evaluator"));

        let check_deep = get("check_eval_deep");
        assert_eq!(check_deep.node_type, NodeType::Switch);
        assert_eq!(check_deep.default.as_deref(), Some("improve_deep"));

        let improve_deep = get("improve_deep");
        assert_eq!(improve_deep.agent.as_deref(), Some("backend/research_compiler"));
        assert_eq!(improve_deep.output_type.as_deref(), Some("backend"));

        let eval_deep2 = get("eval_deep2");
        assert_eq!(eval_deep2.agent.as_deref(), Some("backend/answer_evaluator"));

        let check_deep2 = get("check_eval_deep2");
        assert_eq!(check_deep2.node_type, NodeType::Switch);
        assert_eq!(check_deep2.default.as_deref(), Some("honest_fail_deep"));

        let final_deep = get("final_deep");
        assert_eq!(final_deep.node_type, NodeType::SystemCondition);
        assert_eq!(final_deep.action.as_deref(), Some("aggregate_and_output"));
        assert_eq!(
            final_deep.required.as_deref(),
            Some(&["backend/research_compiler".to_string()][..])
        );

        let final_deep_improved = get("final_deep_improved");
        assert_eq!(final_deep_improved.node_type, NodeType::SystemCondition);
        assert_eq!(
            final_deep_improved.action.as_deref(),
            Some("aggregate_and_output")
        );
        assert_eq!(
            final_deep_improved.required.as_deref(),
            Some(&["backend/research_compiler".to_string()][..])
        );

        let honest_deep = get("honest_fail_deep");
        assert_eq!(honest_deep.agent.as_deref(), Some("backend/research_compiler"));
        assert_eq!(honest_deep.output_type.as_deref(), Some("frontend"));

        let final_web = get("final_web");
        assert_eq!(final_web.node_type, NodeType::SystemCondition);
        assert_eq!(final_web.action.as_deref(), Some("aggregate_and_output"));
        assert_eq!(
            final_web.required.as_deref(),
            Some(&["backend/web_researcher".to_string()][..])
        );

        // Round-trip через конвейер save_workflow
        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);
        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .expect("❌ search-specialist.yaml не прошёл конвейер save_workflow!");
        assert_eq!(wf2.nodes.len(), wf.nodes.len());
        assert_eq!(wf2.edges.len(), wf.edges.len());
    }

    #[test]
    fn test_parse_main_conversation_flow() {
        let path_str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/psychotherapist/transitions/main_conversation_flow.yaml"
        );
        let path = Path::new(path_str);
        assert!(path.exists(), "Файл не найден: {:?}", path);
        let wf = parse_workflow_file(path).expect("Парсинг YAML не удался");
        assert_eq!(wf.name, "Психотерапевт");
        assert!(wf.nodes.len() > 0, "узлы должны быть");
        assert!(wf.edges.len() > 0, "рёбра должны быть");

        // Факт-экстрактор присутствует и читает текст из ноды входа графа
        // (явный поток данных), а не из ambient-контекста.
        let ef = wf.nodes.iter().find(|n| n.id == "extract_facts").unwrap();
        assert_eq!(ef.node_type, NodeType::LlmFactExtractor);
        assert!(ef.input.is_some());
        assert_eq!(
            ef.input.as_deref().unwrap_or(""),
            "{{ nodes.user_message.output.text }}"
        );

        // Точка входа объявлена, разрешается и указывает на ноду-источник.
        let entry = resolve_entry(&wf).expect("entry обязан разрешиться");
        assert_eq!(entry.id, "user_message");
        assert_eq!(entry.node_type, NodeType::UserMessage);
        assert!(
            wf.edges.iter().any(|e| e.from == "user_message"),
            "вход должен быть связан ребром — иначе текст не попадёт в граф"
        );

        // Проверка конфига
        assert!(wf.config.is_some());
        let cfg = wf.config.as_ref().unwrap();
        assert_eq!(cfg.facts_file.as_deref(), Some("facts.yaml"));
        assert!(
            cfg.facts.is_empty(),
            "facts больше не вливаются при парсинге"
        );

        // Ключевая проверка бага: реальный файл графа должен проходить
        // надёжный конвейер save_workflow (нативный serde_yaml + безопасные
        // разделители) и обратно парситься, ПРИЧЁМ структура
        // (узлы, рёбра, вложенные поля ui_pos/inject_response, тексты
        // task/input) должна совпасть побайтово. Этот тест ловит
        // «валидный, но сломанный» YAML (напр. inject_response,
        // уехавший внутрь task, или ui_pos, потерявший отступ).
        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);
        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .expect("❌ Реальный граф не прошёл конвейер save_workflow!");
        assert_eq!(wf2.nodes.len(), wf.nodes.len(), "число узлов");
        assert_eq!(wf2.edges.len(), wf.edges.len(), "число рёбер");

        // Побайтовая сверка каждого узла.
        for n1 in &wf.nodes {
            let n2 = wf2
                .nodes
                .iter()
                .find(|n| n.id == n1.id)
                .unwrap_or_else(|| panic!("узел {} потерян после round-trip", n1.id));
            assert_eq!(n1.node_type, n2.node_type, "type узла {}", n1.id);
            assert_eq!(n1.agent, n2.agent, "agent узла {}", n1.id);
            assert_eq!(n1.task, n2.task, "task узла {}", n1.id);
            assert_eq!(n1.input, n2.input, "input узла {}", n1.id);
            assert_eq!(n1.output_type, n2.output_type, "output_type узла {}", n1.id);
            assert_eq!(
                n1.inject_response, n2.inject_response,
                "inject_response узла {}",
                n1.id
            );
            // ui_pos должен парситься как карта, а не слететь внутрь task.
            assert_eq!(n1.ui_pos, n2.ui_pos, "ui_pos узла {}", n1.id);
            assert!(
                n2.ui_pos.as_ref().map_or(false, |m| m.len() == 2),
                "ui_pos узла {} должен содержать ровно x и y",
                n1.id
            );
        }
    }
    /// Тест круглого стола YAML: читаем → десериализуем → сериализуем → показываем разницу.
    /// Этот тест наглядно демонстрирует, какие поля вылезают в YAML после save_workflow().
    #[test]
    fn test_yaml_roundtrip_serialization() {
        let path_str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/psychotherapist/transitions/main_conversation_flow.yaml"
        );
        let path = Path::new(path_str);
        assert!(path.exists(), "Файл не найден: {:?}", path);

        // Читаем оригинальный YAML как строку
        let original_yaml = std::fs::read_to_string(path).expect("Не удалось прочитать файл");

        // 1) Десериализуем напрямую через serde_yaml (БЕЗ parse_workflow_file,
        //    чтобы не было подмешивания external facts.yaml в config.facts)
        let wf: WorkflowDef =
            serde_yaml::from_str(&original_yaml).expect("Ошибка парсинга YAML через serde_yaml");

        // 2) Сериализуем обратно в YAML
        let serialized = serde_yaml::to_string(&wf).expect("Ошибка сериализации YAML");

        // 3) Надёжный конвейер save_workflow: только безопасные разделители.
        let out = separate_top_level_fields(&serialized);

        // 4) Печатаем оба варианта
        eprintln!("\n========== ОРИГИНАЛЬНЫЙ YAML ==========");
        eprintln!("{}", original_yaml);
        eprintln!("\n========== ПОСЛЕ СЕРИАЛИЗАЦИИ (save_workflow) =========");
        eprintln!("{}", out);
        eprintln!("======================================\n");

        // 5) Проверяем «свежий» парсинг out — не должны потеряться данные
        let wf2: WorkflowDef =
            serde_yaml::from_str(&out).unwrap_or_else(|e| panic!("Свежий парсинг упал: {}", e));

        // Сравниваем ключевые поля
        assert_eq!(wf.name, wf2.name, "name различается после round-trip");
        assert_eq!(
            wf.nodes.len(),
            wf2.nodes.len(),
            "количество nodes различается"
        );
        assert_eq!(
            wf.edges.len(),
            wf2.edges.len(),
            "количество edges различается"
        );

        // Проверяем, что каждый узел сохранил id и type
        for n in &wf.nodes {
            let n2 = wf2
                .nodes
                .iter()
                .find(|x| x.id == n.id)
                .unwrap_or_else(|| panic!("Узел {} пропал после round-trip", n.id));
            assert_eq!(n.node_type, n2.node_type, "type узла {} изменился", n.id);
            assert_eq!(n.agent, n2.agent, "agent узла {} изменился", n.id);
            assert_eq!(n.task, n2.task, "task узла {} изменился", n.id);
            assert_eq!(n.input, n2.input, "input узла {} изменился", n.id);
            assert_eq!(n.action, n2.action, "action узла {} изменился", n.id);
            assert_eq!(n.workflow, n2.workflow, "workflow узла {} изменился", n.id);
            assert_eq!(n.default, n2.default, "default узла {} изменился", n.id);
            assert_eq!(
                n.output_type, n2.output_type,
                "output_type узла {} изменился",
                n.id
            );
            assert_eq!(
                n.cases_priority, n2.cases_priority,
                "cases_priority узла {} изменился",
                n.id
            );
        }

        // 6) Проверяем, что нет null/[]/~ мусора
        let null_count = out.matches(": null").count();
        let empty_list_count = out.matches(": []").count();
        let tilde_count = out.matches(": ~").count();
        let total_garbage = null_count + empty_list_count + tilde_count;
        eprintln!(
            "🧹 null: {}, []: {}, ~: {} (всего мусора: {})",
            null_count, empty_list_count, tilde_count, total_garbage
        );
        assert_eq!(
            total_garbage, 0,
            "В сохранённом YAML найден мусор (null/[]/~).\n\
             Это значит, что где-то в struct-ах не хватает skip_serializing_if.\n\
             null={}, []= {}, ~={}",
            null_count, empty_list_count, tilde_count
        );
    }

    #[test]
    fn condition_router_sequential_target_survives_roundtrip() {
        let source = r#"
name: router
nodes:
  - id: route
    type: condition_router
    conditions:
      - field: has_problem
        equals: true
    logic: any
    true_to: yes
    false_to: no
    sequential_to: after
  - id: yes
    type: note
  - id: no
    type: note
  - id: after
    type: note
edges: []
"#;
        let workflow: WorkflowDef = serde_yaml::from_str(source).expect("parse");
        let serialized = serde_yaml::to_string(&workflow).expect("serialize");
        let reparsed: WorkflowDef = serde_yaml::from_str(&serialized).expect("reparse");
        let router = reparsed
            .nodes
            .iter()
            .find(|node| node.id == "route")
            .expect("router");
        assert_eq!(router.sequential_to.as_deref(), Some("after"));
    }

    /// Тест round-trip через parse_workflow_file — проверяет, что внешние facts
    /// больше не вливаются в config.facts и не дублируются в сохранённом YAML.
    #[test]
    fn test_yaml_roundtrip_with_external_facts() {
        let path_str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/psychotherapist/transitions/main_conversation_flow.yaml"
        );
        let path = Path::new(path_str);
        assert!(path.exists());

        let wf = parse_workflow_file(path).expect("Парсинг не удался");
        let serialized = serde_yaml::to_string(&wf).expect("Сериализация не удалась");
        let out = separate_top_level_fields(&serialized);

        eprintln!("\n========== ПОСЛЕ parse_workflow_file + save_workflow =========");
        eprintln!("{}", out);

        // facts_file должен быть, но facts не должен дублироваться
        assert!(
            !out.contains("\nfacts:"),
            "config.facts не должен появляться в сохранённом YAML!\n\
             Внешние facts должны оставаться только в facts.yaml."
        );

        // Проверяем что нет null мусора
        let null_count = out.matches(": null").count();
        assert_eq!(null_count, 0, "В сериализованном YAML есть null поля!");

        // Проверяем что parent_dir не попал в YAML
        assert!(!out.contains("parent_dir"), "parent_dir должен быть skip");
    }

    #[test]
    fn test_note_node_yaml_roundtrip() {
        let yaml = r#"
name: Test Note
nodes:
  - id: note_1
    type: note
    input: "Важная заметка о соматике"
    ui_pos:
      x: 100
      y: 200
edges: []
"#;
        let wf: WorkflowDef =
            serde_yaml::from_str(yaml).expect("Парсинг YAML с note нодой не удался");
        assert_eq!(wf.nodes.len(), 1);
        let note = &wf.nodes[0];
        assert_eq!(note.id, "note_1");
        assert_eq!(note.node_type, NodeType::Note);
        assert_eq!(note.input.as_deref(), Some("Важная заметка о соматике"));
        assert!(note.ui_pos.is_some());
        assert_eq!(note.ui_pos.as_ref().unwrap().get("x"), Some(&100));
        assert_eq!(note.ui_pos.as_ref().unwrap().get("y"), Some(&200));

        // Сериализация (проверяем через десериализацию обратно)
        let serialized = serde_yaml::to_string(&wf).expect("Сериализация не удалась");
        let out = separate_top_level_fields(&serialized);

        eprintln!("=== Serialized note YAML ===\n{}", out);

        let wf2: WorkflowDef =
            serde_yaml::from_str(&out).expect("Повторный парсинг note YAML не удался");
        let note2 = &wf2.nodes[0];
        assert_eq!(note2.input.as_deref(), Some("Важная заметка о соматике"));

        // Проверяем отсутствие неиспользуемых полей
        assert!(!out.contains("agent:"), "agent не должно быть в note ноде");
        assert!(!out.contains("task:"), "task не должно быть в note ноде");
    }

    #[test]
    fn test_save_workflow_pipeline_block_scalar_indented_line() {
        // Нативный serde_yaml сам корректно форматирует block scalar с
        // отступом внутри (вызов инструмента emit_signal) — без всяких
        // строковых хаков. Проверяем, что надёжный конвейер save_workflow
        // (to_string -> separate_top_level_fields) даёт валидный YAML
        // и текст input совпадает после round-trip.
        let input = "\
среди мишеней по математике переходов определи корневую мишень.
    Затем, тебе надо сохранить тип деструктора.
    emit_signal(\"destructor_type\", \"[номер]\")";

        let node = NodeDef {
            id: "combining_targets".to_string(),
            node_type: NodeType::LlmFreeform,
            input: Some(input.to_string()),
            ..Default::default()
        };
        let wf = WorkflowDef {
            name: "Test Freeform".to_string(),
            description: None,
            visible: true,
            file_stem: String::new(),
            parent_dir: String::new(),
            team: None,
            entry: None,
            config: None,
            strategy: None,
            groups: vec![],
            nodes: vec![node],
            edges: vec![],
        };

        let serialized = serde_yaml::to_string(&wf).expect("Сериализация не удалась");
        let out = separate_top_level_fields(&serialized);

        eprintln!("=== Save workflow YAML ===\n{}", out);

        // Ключевая проверка: сгенерированный YAML обратно парсится без ошибок.
        let wf2: WorkflowDef = serde_yaml::from_str(&out)
            .expect("❌ Сгенерированный YAML с отступом внутри input невалиден!");
        assert_eq!(wf2.nodes.len(), 1);
        assert_eq!(
            wf2.nodes[0].input.as_deref(),
            Some(input),
            "Текст input должен совпадать после round-trip"
        );
    }

    #[test]
    fn test_save_workflow_pipeline_roundtrip() {
        // Надёжный конвейер save_workflow: to_string -> separate_top_level_fields.
        // Раньше сюда добавлялись строковые трансформеры отступов, которые
        // ломали YAML ("could not find expected ':'"). Проверяем, что
        // нативный вывод сериализуется и обратно парсится без потерь.
        let input = "среди мишеней по математике переходов определи корневую мишень, откуда произрастают все остальные.\n\nЗатем, тебе надо сохранить тип деструктора (убеждения) у корневой мишени. Вызови инструмент emit_signal с результатами анализа:\n\nemit_signal(\"destructor_type\", \"[номер цифру от 1 до 9 включительно]\")";
        let node = NodeDef {
            id: "combining_targets".to_string(),
            node_type: NodeType::LlmFreeform,
            input: Some(input.to_string()),
            ..Default::default()
        };
        let wf = WorkflowDef {
            name: "Test Freeform".to_string(),
            description: None,
            visible: true,
            file_stem: String::new(),
            parent_dir: String::new(),
            team: None,
            entry: None,
            config: None,
            strategy: None,
            groups: vec![],
            nodes: vec![node],
            edges: vec![],
        };

        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);

        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .expect("❌ Пайплайн save_workflow сгенерировал невалидный YAML!");
        assert_eq!(wf2.nodes.len(), 1);
        assert_eq!(
            wf2.nodes[0].input.as_deref(),
            Some(input),
            "Текст input должен совпадать после round-trip через полный пайплайн"
        );
    }

    #[test]
    fn test_save_workflow_pipeline_block_scalar_with_dash() {
        // Block scalar (task/input), чьё содержимое начинается с "- "
        // (маркированный список). Раньше строковый трансформер ошибочно
        // трактовал это как YAML-последовательность и «съедал» строки файла
        // ("did not find expected '-' indicator"). Нативный serde_yaml
        // без хаков обрабатывает это корректно.
        let task = "- определи корневую мишень среди мишеней по математике переходов\n- сохрани тип деструктора (убеждения) у корневой мишени\n- вызови emit_signal(\"destructor_type\", \"[цифра 1-9]\")";

        let node1 = NodeDef {
            id: "analyzer".to_string(),
            node_type: NodeType::LlmWorker,
            agent: Some("some_agent".to_string()),
            task: Some(task.to_string()),
            ..Default::default()
        };
        // Второй узел — чтобы убедиться, что строки ПОСЛЕ блока не «съедаются».
        let node2 = NodeDef {
            id: "emitter".to_string(),
            node_type: NodeType::SignalRouter,
            signal_name: Some("destructor_type".to_string()),
            ..Default::default()
        };
        let wf = WorkflowDef {
            name: "Test Graph".to_string(),
            description: None,
            visible: true,
            file_stem: String::new(),
            parent_dir: String::new(),
            team: None,
            entry: None,
            config: None,
            strategy: None,
            groups: vec![],
            nodes: vec![node1, node2],
            edges: vec![],
        };

        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);

        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .expect("❌ Пайплайн save_workflow сгенерировал невалидный YAML!");
        assert_eq!(wf2.nodes.len(), 2, "Второй узел не должен быть потерян");
        assert_eq!(
            wf2.nodes[0].task.as_deref(),
            Some(task),
            "Текст task должен совпадать после round-trip"
        );
        assert_eq!(wf2.nodes[1].id, "emitter");
    }

    #[test]
    fn debug_real_workflow_pipeline() {
        let path_str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/psychotherapist/transitions/main_conversation_flow.yaml"
        );
        let content = std::fs::read_to_string(path_str).expect("read");
        let wf: WorkflowDef = serde_yaml::from_str(&content).expect("parse original");

        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);

        match serde_yaml::from_str::<WorkflowDef>(&yaml_final) {
            Ok(_) => eprintln!("REAL WORKFLOW OK"),
            Err(e) => {
                eprintln!("=== REAL WORKFLOW INVALID: {} ===", e);
                eprintln!("{}", yaml_final);
                panic!("invalid");
            }
        }
    }

    #[test]
    fn debug_repro_large_graph() {
        let mut nodes = Vec::new();
        // Узел с task, содержащим маркированный список (буллеты с "- ")
        nodes.push(NodeDef {
            id: "analyzer".to_string(),
            node_type: NodeType::LlmWorker,
            agent: Some("analyst".to_string()),
            task: Some(
                "среди мишеней по математике переходов определи корневую мишень:\n- определи корневую мишень\n- сохрани тип деструктора (убеждения)\n- вызови emit_signal(\"destructor_type\", \"[1-9]\")".to_string(),
            ),
            ..Default::default()
        });
        // Switch с cases_priority
        nodes.push(NodeDef {
            id: "router".to_string(),
            node_type: NodeType::Switch,
            switch_field: Some("phase".to_string()),
            cases_priority: Some(vec![
                PriorityCase {
                    key: "phase_1".to_string(),
                    to: "analyzer".to_string(),
                },
                PriorityCase {
                    key: "phase_2".to_string(),
                    to: "emitter".to_string(),
                },
            ]),
            default: Some("analyzer".to_string()),
            ..Default::default()
        });
        // input с шаблоном {{ }}
        nodes.push(NodeDef {
            id: "extractor".to_string(),
            node_type: NodeType::LlmFactExtractor,
            input: Some("Проанализируй:\n{{ user_message }}\nсигналы: {{ signals }}".to_string()),
            ..Default::default()
        });
        // note с многострочным текстом
        nodes.push(NodeDef {
            id: "note1".to_string(),
            node_type: NodeType::Note,
            task: Some("заметка\n- пункт а\n- пункт б".to_string()),
            ..Default::default()
        });
        // signal_router
        nodes.push(NodeDef {
            id: "emitter".to_string(),
            node_type: NodeType::SignalRouter,
            signal_name: Some("destructor_type".to_string()),
            ..Default::default()
        });
        // sub_workflow
        nodes.push(NodeDef {
            id: "sub1".to_string(),
            node_type: NodeType::SubWorkflow,
            workflow: Some("other_flow".to_string()),
            ..Default::default()
        });
        // condition_check
        nodes.push(NodeDef {
            id: "cond1".to_string(),
            node_type: NodeType::ConditionCheck,
            field: Some("phase".to_string()),
            ..Default::default()
        });
        // return
        nodes.push(NodeDef {
            id: "ret1".to_string(),
            node_type: NodeType::Return,
            ..Default::default()
        });
        // llm_sequential_switch
        nodes.push(NodeDef {
            id: "seq1".to_string(),
            node_type: NodeType::LlmSequentialSwitch,
            ..Default::default()
        });
        // system_condition
        nodes.push(NodeDef {
            id: "sys1".to_string(),
            node_type: NodeType::SystemCondition,
            action: Some("do_thing".to_string()),
            ..Default::default()
        });
        // llm_freeform с task
        nodes.push(NodeDef {
            id: "free1".to_string(),
            node_type: NodeType::LlmFreeform,
            input: Some("свободная форма\n- один\n- два".to_string()),
            ..Default::default()
        });

        let wf = WorkflowDef {
            name: "Repro Graph".to_string(),
            description: None,
            visible: true,
            file_stem: String::new(),
            parent_dir: String::new(),
            team: None,
            entry: None,
            config: Some(WorkflowConfig {
                facts_file: Some("facts.yaml".to_string()),
                extractor_prompt: Some("извлеки факты".to_string()),
                ..Default::default()
            }),
            strategy: None,
            groups: vec![],
            nodes,
            edges: vec![
                EdgeDef {
                    from: "extractor".to_string(),
                    to: "router".to_string(),
                    case: None,
                    condition: None,
                },
                EdgeDef {
                    from: "router".to_string(),
                    to: "analyzer".to_string(),
                    case: Some("phase_1".to_string()),
                    condition: None,
                },
                EdgeDef {
                    from: "router".to_string(),
                    to: "emitter".to_string(),
                    case: Some("phase_2".to_string()),
                    condition: None,
                },
            ],
        };

        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);

        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .expect("❌ РЕПРО: полный граф сгенерировал невалидный YAML!");
        assert_eq!(wf2.nodes.len(), 11, "все узлы должны сохраниться");
    }

    #[test]
    fn test_parse_coding_team_workflow() {
        // «Кодер» — пайплайн-исполнитель: применяет правки (работчая директория,
        // вне — плашка юзеру). Вся планирование — в «Аналитике кода».
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/coder/transitions/coding-team.yaml"
        ));
        assert!(path.exists(), "Файл не найден: {:?}", path);
        let wf = parse_workflow_file(path).expect("Парсинг YAML не удался");
        assert_eq!(wf.name, "Кодер");

        // Конфиг: запись — workdir, вне — prompt
        let cfg = wf.config.as_ref().expect("config должен быть");
        assert_eq!(cfg.facts_file.as_deref(), Some("facts.yaml"));
        assert_eq!(cfg.max_steps, Some(200));
        assert!(cfg.facts.is_empty(), "facts не вливаются при парсинге");
        assert_eq!(cfg.write_root.as_deref(), Some("workdir"));
        assert_eq!(cfg.write_outside.as_deref(), Some("prompt"));

        // Узлы «Кодера»
        let expected_nodes = [
            "extract_facts",
            "route",
            "call_ux_ui_designer",
            "call_design_coder",
            "call_primary_coder_direct",
            "call_apply_plan",
            "call_qa_verify",
            "check_verify",
            "final_success",
            "note_need_analyst",
        ];
        for id in &expected_nodes {
            assert!(
                wf.nodes.iter().any(|n| n.id == *id),
                "узел '{}' не найден в workflow",
                id
            );
        }
        // «Кодер» не содержит аналитических веток
        for forbidden in [
            "call_bug_analyst",
            "call_task_planner",
            "call_search_for_bug",
        ] {
            assert!(
                !wf.nodes.iter().any(|n| n.id == forbidden),
                "узел '{}' не должен быть в «Кодере»",
                forbidden
            );
        }

        let get = |id: &str| {
            wf.nodes
                .iter()
                .find(|n| n.id == id)
                .unwrap_or_else(|| panic!("узел {} не найден", id))
        };

        assert_eq!(get("extract_facts").node_type, NodeType::LlmFactExtractor);
        assert_eq!(get("route").node_type, NodeType::Switch);
        let route_cases = get("route").cases_priority.as_ref().unwrap();
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_bug" && c.to == "call_apply_plan"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_feature" && c.to == "call_apply_plan"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "has_approved_plan" && c.to == "call_apply_plan"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_design" && c.to == "call_ux_ui_designer"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_direct_code" && c.to == "call_primary_coder_direct"));
        assert_eq!(get("route").default.as_deref(), Some("note_need_analyst"));

        assert_eq!(get("call_ux_ui_designer").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_ux_ui_designer").agent.as_deref(),
            Some("ux_ui_designer")
        );
        assert_eq!(get("call_design_coder").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_design_coder").agent.as_deref(),
            Some("primary_coder")
        );
        assert_eq!(
            get("call_primary_coder_direct").agent.as_deref(),
            Some("primary_coder")
        );

        // Применение плана — честный ответ «нет плана», если его нет
        assert_eq!(get("call_apply_plan").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_apply_plan").agent.as_deref(),
            Some("primary_coder")
        );
        assert_eq!(
            get("call_apply_plan").output_type.as_deref(),
            Some("backend")
        );
        assert!(get("call_apply_plan")
            .task
            .as_deref()
            .unwrap_or_default()
            .contains("Нет утверждённого плана"));

        assert_eq!(get("call_qa_verify").node_type, NodeType::LlmWorker);
        assert_eq!(get("call_qa_verify").agent.as_deref(), Some("qa_diagnost"));

        assert_eq!(get("check_verify").node_type, NodeType::Switch);
        let verify_cases = get("check_verify").cases_priority.as_ref().unwrap();
        assert!(verify_cases
            .iter()
            .any(|c| c.key == "pass" && c.to == "final_success"));
        assert_eq!(
            get("check_verify").default.as_deref(),
            Some("call_apply_plan")
        );

        assert_eq!(get("final_success").node_type, NodeType::SystemCondition);
        assert_eq!(
            get("final_success").action.as_deref(),
            Some("aggregate_and_output")
        );

        assert_eq!(get("note_need_analyst").node_type, NodeType::Note);

        assert_edges_reference_existing_nodes(&wf);
        assert_roundtrip_preserves_nodes(&wf, "coding-team.yaml");
    }

    #[test]
    fn test_parse_analyst_team_workflow() {
        // «Аналитик кода» — читает код, разбирается в проблеме, составляет план.
        // Запись — только в `.agents_workspace`, вне — жёсткий запрет (deny).
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../agents/coder/transitions/analyst-team.yaml"
        ));
        assert!(path.exists(), "Файл не найден: {:?}", path);
        let wf = parse_workflow_file(path).expect("Парсинг YAML не удался");
        assert_eq!(wf.name, "Аналитик кода");

        let cfg = wf.config.as_ref().expect("config должен быть");
        assert_eq!(cfg.facts_file.as_deref(), Some("facts.yaml"));
        assert_eq!(cfg.max_steps, Some(200));
        assert!(cfg.facts.is_empty(), "facts не вливаются при парсинге");
        assert_eq!(cfg.write_root.as_deref(), Some("workspace"));
        assert_eq!(cfg.write_outside.as_deref(), Some("deny"));

        let expected_nodes = [
            "extract_facts",
            "route",
            "call_code_explainer",
            "call_project_mapper",
            "call_research_team",
            "final_research_output",
            "call_qa_diagnost_direct",
            "call_bug_analyst",
            "route_search",
            "call_search_for_bug",
            "call_qa_reproduce",
            "check_qa_repro",
            "call_task_planner",
            "call_arch_reviewer",
            "check_plan",
            "final_plan",
            "honest_fail_bug",
            "note_use_coder",
        ];
        for id in &expected_nodes {
            assert!(
                wf.nodes.iter().any(|n| n.id == *id),
                "узел '{}' не найден в workflow",
                id
            );
        }
        // «Аналитик» не применяет правки
        for forbidden in [
            "call_primary_coder_direct",
            "call_design_coder",
            "call_apply_plan",
        ] {
            assert!(
                !wf.nodes.iter().any(|n| n.id == forbidden),
                "узел '{}' не должен быть в «Аналитике кода»",
                forbidden
            );
        }

        let get = |id: &str| {
            wf.nodes
                .iter()
                .find(|n| n.id == id)
                .unwrap_or_else(|| panic!("узел {} не найден", id))
        };

        assert_eq!(get("extract_facts").node_type, NodeType::LlmFactExtractor);
        assert_eq!(get("route").node_type, NodeType::Switch);
        let route_cases = get("route").cases_priority.as_ref().unwrap();
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_question" && c.to == "call_code_explainer"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_mapping" && c.to == "call_project_mapper"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "needs_search" && c.to == "call_research_team"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_testing" && c.to == "call_qa_diagnost_direct"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_bug" && c.to == "call_bug_analyst"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_feature" && c.to == "call_task_planner"));
        // Прямое кодирование/дизайн — уводим на «Кодер»
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_direct_code" && c.to == "note_use_coder"));
        assert!(route_cases
            .iter()
            .any(|c| c.key == "is_design" && c.to == "note_use_coder"));

        assert_eq!(get("call_code_explainer").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_code_explainer").agent.as_deref(),
            Some("code_explainer")
        );
        assert_eq!(
            get("call_code_explainer").output_type.as_deref(),
            Some("frontend")
        );

        assert_eq!(get("call_project_mapper").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_project_mapper").agent.as_deref(),
            Some("project_mapper")
        );

        assert_eq!(get("call_bug_analyst").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_bug_analyst").agent.as_deref(),
            Some("bug_analyst")
        );
        assert_eq!(
            get("call_bug_analyst").output_type.as_deref(),
            Some("backend")
        );

        assert_eq!(get("route_search").node_type, NodeType::ConditionCheck);
        assert_eq!(get("route_search").field.as_deref(), Some("needs_docs"));

        assert_eq!(get("call_qa_reproduce").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_qa_reproduce").agent.as_deref(),
            Some("qa_diagnost")
        );

        assert_eq!(get("check_qa_repro").node_type, NodeType::Switch);
        let repro_cases = get("check_qa_repro").cases_priority.as_ref().unwrap();
        assert!(repro_cases
            .iter()
            .any(|c| c.key == "bug_captured" && c.to == "call_task_planner"));
        assert_eq!(
            get("check_qa_repro").default.as_deref(),
            Some("honest_fail_bug")
        );

        assert_eq!(get("call_task_planner").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_task_planner").agent.as_deref(),
            Some("task_planner")
        );

        assert_eq!(get("call_arch_reviewer").node_type, NodeType::LlmWorker);
        assert_eq!(
            get("call_arch_reviewer").agent.as_deref(),
            Some("arch_reviewer")
        );

        assert_eq!(get("check_plan").node_type, NodeType::Switch);
        let plan_cases = get("check_plan").cases_priority.as_ref().unwrap();
        assert!(plan_cases
            .iter()
            .any(|c| c.key == "pass" && c.to == "final_plan"));
        assert_eq!(
            get("check_plan").default.as_deref(),
            Some("call_task_planner")
        );

        assert_eq!(get("final_plan").node_type, NodeType::SystemCondition);
        assert_eq!(
            get("final_plan").action.as_deref(),
            Some("aggregate_and_output")
        );

        assert_eq!(get("honest_fail_bug").node_type, NodeType::LlmWorker);
        assert_eq!(get("honest_fail_bug").agent.as_deref(), Some("bug_analyst"));
        assert_eq!(
            get("honest_fail_bug").output_type.as_deref(),
            Some("frontend")
        );

        assert_eq!(get("note_use_coder").node_type, NodeType::Note);

        assert_edges_reference_existing_nodes(&wf);
        assert_roundtrip_preserves_nodes(&wf, "analyst-team.yaml");
    }

    fn assert_edges_reference_existing_nodes(wf: &WorkflowDef) {
        let node_ids: Vec<&str> = wf.nodes.iter().map(|n| n.id.as_str()).collect();
        for edge in &wf.edges {
            assert!(
                node_ids.contains(&edge.from.as_str()),
                "ребро from='{}' ссылается на несуществующий узел",
                edge.from
            );
            if edge.to != "END" {
                assert!(
                    node_ids.contains(&edge.to.as_str()),
                    "ребро to='{}' ссылается на несуществующий узел",
                    edge.to
                );
            }
        }
    }

    fn assert_roundtrip_preserves_nodes(wf: &WorkflowDef, label: &str) {
        let yaml_str = serde_yaml::to_string(wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);
        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .unwrap_or_else(|e| panic!("❌ {} не прошёл конвейер save_workflow: {}", label, e));
        assert_eq!(wf2.nodes.len(), wf.nodes.len(), "число узлов ({})", label);
        assert_eq!(wf2.edges.len(), wf.edges.len(), "число рёбер ({})", label);

        for n1 in &wf.nodes {
            let n2 =
                wf2.nodes.iter().find(|n| n.id == n1.id).unwrap_or_else(|| {
                    panic!("узел {} потерян после round-trip ({})", n1.id, label)
                });
            assert_eq!(
                n1.node_type, n2.node_type,
                "type узла {} ({})",
                n1.id, label
            );
            assert_eq!(n1.agent, n2.agent, "agent узла {} ({})", n1.id, label);
            assert_eq!(n1.task, n2.task, "task узла {} ({})", n1.id, label);
            assert_eq!(
                n1.output_type, n2.output_type,
                "output_type узла {} ({})",
                n1.id, label
            );
        }
    }

    // Интеграционный тест coding-team вынесен в domain::pipeline_test
    // (test_cases/fixtures/coding_team_bugfix1/)

    #[test]
    fn debug_stage_dump() {
        let input = "среди мишеней по математике переходов определи корневую мишень, откуда произрастают все остальные.\n\nЗатем, тебе надо сохранить тип деструктора (убеждения) у корневой мишени. Вызови инструмент emit_signal с результатами анализа:\n\nemit_signal(\"destructor_type\", \"[номер цифру от 1 до 9 включительно]\")";
        let node = NodeDef {
            id: "combining_targets".to_string(),
            node_type: NodeType::LlmFreeform,
            input: Some(input.to_string()),
            ..Default::default()
        };
        let wf = WorkflowDef {
            name: "Test Freeform".to_string(),
            description: None,
            visible: true,
            file_stem: String::new(),
            parent_dir: String::new(),
            team: None,
            entry: None,
            config: None,
            strategy: None,
            groups: vec![],
            nodes: vec![node],
            edges: vec![],
        };
        let yaml_str = serde_yaml::to_string(&wf).expect("ser");
        let yaml_final = separate_top_level_fields(&yaml_str);
        let wf2: WorkflowDef = serde_yaml::from_str(&yaml_final)
            .expect("❌ Пайплайн save_workflow сгенерировал невалидный YAML!");
        assert_eq!(wf2.nodes[0].input.as_deref(), Some(input));
    }

    // =======================================================================
    // ГРУППЫ НОД (Group) — секция `groups:` + поле `group:` у ноды
    // =======================================================================

    const GRAPH_WITH_GROUPS: &str = r#"
name: Группы
entry: user_message

strategy: fused

# Явный пустой config: без него редактор дописал бы `config: null`, и файл
# отличался бы от нормализованного (диагностика YAML_FIELD_ADDED).
config: {}

groups:
  - id: intake_group
    title: "Первичный анализ"
    fused_instruction: "Извлеки факты."
    fused_keys:
      - id: has_problem
  - id: healing_group
    title: "Исцеление"
    fused_agent: neuro_healer
    tools: [ReadSection]
    fused_instruction: "Найди паттерн и вызови ReadSection."
    # Рамку растянули вручную: автор владеет её геометрией, свободное место
    # внутри неё — под новые ноды.
    ui_pos: { x: 40, y: 60 }
    ui_size: { w: 640, h: 320 }

nodes:
  - id: user_message
    type: user_message
    group: intake_group
  - id: extract_facts
    type: llm_fact_extractor
    group: intake_group
    input: '{{ nodes.user_message.output.text }}'
  - id: call_healer
    type: llm_worker
    group: healing_group
    agent: neuro_healer

edges:
  - from: user_message
    to: extract_facts
  - from: extract_facts
    to: call_healer
"#;

    use crate::domain::workflow_engine::editor_fidelity::analyze_workflow_fidelity;

    #[test]
    fn groups_survive_save_workflow_roundtrip() {
        // ГЕЙТ G2: если `groups`/`group` не попадут в `WorkflowDef`, `save_workflow`
        // (serde_yaml → to_string) выбросит секцию из файла МОЛЧА, и всё управление
        // группами с холста будет теряться при первом же сохранении.
        let wf = wf_from_yaml(GRAPH_WITH_GROUPS);
        assert_eq!(wf.groups.len(), 2);
        assert_eq!(wf.strategy.as_deref(), Some("fused"));

        let yaml = separate_top_level_fields(&serde_yaml::to_string(&wf).expect("ser"));
        assert!(yaml.contains("groups:"), "секция groups потерялась:\n{}", yaml);
        assert!(yaml.contains("group: intake_group"), "поле group потерялось:\n{}", yaml);

        let wf2: WorkflowDef = serde_yaml::from_str(&yaml).expect("reparse");
        assert_eq!(wf2.groups, wf.groups, "группы не равны после round-trip");
        assert_eq!(
            wf2.nodes.iter().map(|n| n.group.clone()).collect::<Vec<_>>(),
            vec![
                Some("intake_group".to_string()),
                Some("intake_group".to_string()),
                Some("healing_group".to_string())
            ]
        );
    }

    #[test]
    fn group_ui_size_survives_roundtrip() {
        // Геометрия растянутой рамки — единственное, что отличает её от
        // производной от bbox нод. Потеряется в YAML → рамка «схлопнется» сама
        // при следующем открытии файла, и автор потеряет свободное место,
        // которое сам отрисовал.
        let wf = wf_from_yaml(GRAPH_WITH_GROUPS);
        let healing = wf.groups.iter().find(|g| g.id == "healing_group").unwrap();
        let size = healing.ui_size.as_ref().expect("ui_size прочитан");
        assert_eq!(size.get("w"), Some(&640));
        assert_eq!(size.get("h"), Some(&320));
        assert_eq!(healing.ui_pos.as_ref().unwrap().get("x"), Some(&40));

        let yaml = serde_yaml::to_string(&wf).expect("ser");
        assert!(yaml.contains("ui_size"), "ui_size потерялся:\n{}", yaml);
        let wf2: WorkflowDef = serde_yaml::from_str(&yaml).expect("reparse");
        assert_eq!(
            wf2.groups.iter().find(|g| g.id == "healing_group").unwrap().ui_size,
            healing.ui_size,
            "размер рамки не равен после round-trip"
        );
    }

    #[test]
    fn group_without_ui_size_keeps_the_key_out_of_yaml() {
        // Старый файл без `ui_size` обязан открываться, а сохранение не должно
        // дописывать в него поле, которого автор не задавал (тот же контракт,
        // что у `visible` и `strategy`).
        //
        // Проверяем БЛОК конкретной группы, а не весь YAML: у `healing_group`
        // в общей фикстуре `ui_size` есть, и поиск подстроки по файлу «поймал»
        // бы чужую группу — тест проверял не то, что думал.
        let wf = wf_from_yaml(GRAPH_WITH_GROUPS);
        let intake = wf.groups.iter().find(|g| g.id == "intake_group").unwrap();
        assert_eq!(intake.ui_size, None);
        assert_eq!(intake.ui_pos, None);

        let yaml = serde_yaml::to_string(&wf).expect("ser");
        let reparsed: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml -> value");
        let intake_block = reparsed
            .get("groups")
            .and_then(|g| g.as_sequence())
            .and_then(|list| {
                list.iter()
                    .find(|item| item.get("id").and_then(|v| v.as_str()) == Some("intake_group"))
            })
            .expect("секция groups разобрана");
        assert!(
            intake_block.get("ui_size").is_none(),
            "рамка без явного размера получила ui_size:\n{:?}",
            intake_block
        );
        assert!(intake_block.get("ui_pos").is_none());
    }

    #[test]
    fn group_tools_and_fused_keys_are_read() {
        let wf = wf_from_yaml(GRAPH_WITH_GROUPS);
        let healing = wf.groups.iter().find(|g| g.id == "healing_group").unwrap();
        assert_eq!(healing.tools, vec!["ReadSection".to_string()]);
        let intake = wf.groups.iter().find(|g| g.id == "intake_group").unwrap();
        let ids: Vec<&str> = intake.fused_keys.iter().map(|k| k.id.as_str()).collect();
        assert_eq!(ids, vec!["has_problem"]);
        assert_eq!(intake.title, "Первичный анализ");
    }

    #[test]
    fn flat_graphs_have_no_groups_and_serialize_without_the_key() {
        // ГЕЙТ G1: у 6 существующих плоских графов секции `groups:` быть не должно
        // НИ В ПАРСЕ, НИ В СГЕНЕРИРОВАННОМ YAML — иначе редактор допишет пустую
        // секцию в файлы, которые её не просили.
        let wf = wf_from_yaml("name: X\nentry: n\nnodes:\n  - id: n\n    type: user_message\nedges: []\n");
        assert!(wf.groups.is_empty());
        let yaml = serde_yaml::to_string(&wf).expect("ser");
        assert!(
            !yaml.contains("groups:") && !yaml.contains("group:"),
            "пустые группы попали в YAML:\n{}",
            yaml
        );
    }

    #[test]
    fn groups_section_alone_is_a_broken_graph_not_a_data_file() {
        // Объявление `groups:` без `nodes:` — сломанный фазовый граф. Молчаливый
        // пропуск выглядел бы как «файла нет»; честная ошибка — как диагноз.
        let src: serde_yaml::Value =
            serde_yaml::from_str("name: X\ngroups:\n  - id: g\n    title: t\n").unwrap();
        assert!(
            declares_graph(&src),
            "секция groups обязана объявлять файл графом"
        );
        let err = into_workflow(src, Path::new("broken.yaml")).expect_err("граф сломан");
        assert!(err.contains("nodes"), "ошибка не про отсутствие nodes: {}", err);
    }

    #[test]
    fn data_files_are_still_not_graphs() {
        // Регресс `declares_graph`: расширение признака на `groups` не должно
        // превратить файлы данных (facts.yaml, rules.yaml) в графы.
        for rel in DATA_FILES {
            let path = workspace_root().join("agents").join(rel);
            let source = read_yaml_source(&path).expect("валидный YAML");
            assert!(!declares_graph(&source), "{} ошибочно объявлен графом", rel);
        }
    }

    #[test]
    fn group_reference_to_missing_group_is_diagnosed() {
        let src: serde_yaml::Value = serde_yaml::from_str(
            "name: X\nentry: n\ngroups:\n  - id: g1\n    title: t\nnodes:\n  - id: n\n    type: user_message\n    group: ghost\nedges: []\n",
        )
        .unwrap();
        let wf: WorkflowDef = serde_yaml::from_value(src.clone()).unwrap();
        let diagnostics = analyze_workflow_fidelity(&src, &wf).unwrap();
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"GROUP_REF_MISSING"), "коды: {:?}", codes);
    }

    #[test]
    fn empty_group_and_duplicate_ids_are_diagnosed() {
        let src: serde_yaml::Value = serde_yaml::from_str(
            "name: X\nentry: n\ngroups:\n  - id: g1\n    title: t\n  - id: g1\n    title: t2\nnodes:\n  - id: n\n    type: user_message\n    group: g1\nedges: []\n",
        )
        .unwrap();
        let wf: WorkflowDef = serde_yaml::from_value(src.clone()).unwrap();
        let diagnostics = analyze_workflow_fidelity(&src, &wf).unwrap();
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"GROUP_ID_DUPLICATE"), "коды: {:?}", codes);

        // Пустая группа (нод нет) — тоже диагностика: рамке нечего обводить.
        let src2: serde_yaml::Value = serde_yaml::from_str(
            "name: X\nentry: n\ngroups:\n  - id: solo\n    title: t\n    fused_instruction: \"сделай\"\nnodes:\n  - id: n\n    type: user_message\nedges: []\n",
        )
        .unwrap();
        let wf2: WorkflowDef = serde_yaml::from_value(src2.clone()).unwrap();
        let d2 = analyze_workflow_fidelity(&src2, &wf2).unwrap();
        let codes2: Vec<&str> = d2.iter().map(|d| d.code.as_str()).collect();
        assert!(codes2.contains(&"GROUP_EMPTY"), "коды: {:?}", codes2);
    }

    #[test]
    fn node_reference_inside_fused_instruction_is_diagnosed() {
        // В FUSED ноды группы не выполняются по отдельности, поэтому `{{ nodes.X.output }}`
        // в fused_instruction уедет в промпт литералом (resolve_template молча
        // оставляет неизвестные плейсхолдеры). Отказ должен быть виден ДО запуска.
        let src: serde_yaml::Value = serde_yaml::from_str(
            "name: X\nentry: n\ngroups:\n  - id: g\n    title: t\n    fused_instruction: \"Возьми {{ nodes.extract_facts.output }} и сделай вывод\"\nnodes:\n  - id: n\n    type: user_message\n    group: g\nedges: []\n",
        )
        .unwrap();
        let wf: WorkflowDef = serde_yaml::from_value(src.clone()).unwrap();
        let diagnostics = analyze_workflow_fidelity(&src, &wf).unwrap();
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"GROUP_FUSED_NODE_REF"), "коды: {:?}", codes);
    }

    #[test]
    fn group_without_instruction_but_with_tools_is_diagnosed() {
        let src: serde_yaml::Value = serde_yaml::from_str(
            "name: X\nentry: n\ngroups:\n  - id: g\n    title: t\n    tools: [ReadSection]\nnodes:\n  - id: n\n    type: user_message\n    group: g\nedges: []\n",
        )
        .unwrap();
        let wf: WorkflowDef = serde_yaml::from_value(src.clone()).unwrap();
        let diagnostics = analyze_workflow_fidelity(&src, &wf).unwrap();
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(
            codes.contains(&"GROUP_FUSED_WITHOUT_INSTRUCTION"),
            "коды: {:?}",
            codes
        );
    }

    #[test]
    fn fused_keys_accept_short_and_full_forms() {
        // Короткая форма — для обычных boolean-ключей; полная нужна только
        // когда у ключа есть `values` (строковый) или пояснение `criteria`.
        let short: WorkflowDef = wf_from_yaml(
            "name: X\nentry: n\ngroups:\n  - id: g\n    title: t\n    fused_instruction: \"сделай\"\n    fused_keys: [need_handedness]\nnodes:\n  - id: n\n    type: user_message\n    group: g\nedges: []\n",
        );
        let key = &short.groups[0].fused_keys[0];
        assert_eq!(key.id, "need_handedness");
        assert!(key.values.is_empty(), "короткая форма = boolean-ключ");

        let full: WorkflowDef = wf_from_yaml(
            "name: X\nentry: n\ngroups:\n  - id: g\n    title: t\n    fused_instruction: \"сделай\"\n    fused_keys:\n      - id: target_kind\n        values: [one, many]\nnodes:\n  - id: n\n    type: user_message\n    group: g\nedges: []\n",
        );
        let key = &full.groups[0].fused_keys[0];
        assert_eq!(key.values, vec!["one".to_string(), "many".to_string()]);
    }

    #[test]
    fn group_tools_without_fused_agent_is_diagnosed() {
        // Инструменты группы резолвятся из `mcp_servers` агента. Без агента их
        // неоткуда взять — объявление было бы ложью.
        let src: serde_yaml::Value = serde_yaml::from_str(
            "name: X\nentry: n\ngroups:\n  - id: g\n    title: t\n    fused_instruction: \"сделай\"\n    tools: [ReadSection]\nnodes:\n  - id: n\n    type: user_message\n    group: g\nedges: []\n",
        )
        .unwrap();
        let wf: WorkflowDef = serde_yaml::from_value(src.clone()).unwrap();
        let diagnostics = analyze_workflow_fidelity(&src, &wf).unwrap();
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(
            codes.contains(&"GROUP_FUSED_TOOLS_WITHOUT_AGENT"),
            "коды: {:?}",
            codes
        );
    }

    #[test]
    fn valid_groups_produce_no_diagnostics() {
        let src: serde_yaml::Value =
            serde_yaml::from_str(GRAPH_WITH_GROUPS).unwrap();
        let wf: WorkflowDef = serde_yaml::from_value(src.clone()).unwrap();
        let diagnostics = analyze_workflow_fidelity(&src, &wf).unwrap();
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(
            codes.is_empty(),
            "корректный фазовый граф не должен давать диагностику: {:?} @ {:?}",
            codes,
            diagnostics
                .iter()
                .map(|d| format!("{} ({})", d.location, d.message))
                .collect::<Vec<_>>()
        );
    }
}
