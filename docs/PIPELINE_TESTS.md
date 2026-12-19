# Pipeline Tests

Система тестирования workflow-пайплайнов (YAML графов) с fixture-папками.

## Структура fixture-папки

Каждый тест — отдельная папка в `test_cases/fixtures/<test_id>/`:

```
test_cases/fixtures/coding_team_bugfix1/
├── task.md          # Описание задачи для LLM (user_text)
├── buggy.py         # Исходный файл с багом (копируется в workspace)
├── expected.py      # Эталонный файл (для визуального сравнения)
└── validation.json  # Правила 3-уровневой валидации
```

Необязательный `turns.md` — многоходовый диалог ([раздел ниже](#многоходовый-диалог-turnsmd)).
В мульти-кейс-папке (`task<N>.md` + `validation<N>.json`, id = `<папка>::task<N>`) файлы ходов —
`turns<N>.md` с тем же суффиксом.

### Формат validation.json

```json
{
  "workflow_name": "Аналитик кода",
  "model_path": "D:\\nn\\models\\llm\\uncen\\qwen3.8-9b\\Qwen3.8-9B-heretic-uncensored.i1-IQ4_NL.gguf",
  "timeout_sec": 600,
  "source_file": "buggy.py",
  "target_path": ".agents_workspace/test_task/buggy.py",
  "plan_file": "plan.md",
  "plan_target": ".agents_workspace/task.md",
  "levels": {
    "structure": {
      "required_agents": ["bug_analyst", "task_planner"],
      "forbidden_paths": ["primary_coder"]
    },
    "file_change": { "must_contain": [], "must_not_contain": [] },
    "functional": {
      "run_cmd": "echo PASS",
      "expected_stdout_contains": "PASS"
    }
  }
}
```

> `plan_file` / `plan_target` (необязательные): если заданы, файл `plan.md` из fixture-папки
> копируется в `.agents_workspace/task.md` перед запуском. Нужно для пайплайна «Кодер»,
> который применяет утверждённый план. Для пайплайна «Аналитик кода» не используются.

## 3-уровневая валидация

| Уровень | Что проверяется | Механика |
|---------|----------------|----------|
| **L1 Structure** | Пайплайн отработал, агенты вызваны | `result.is_ok()`, `messages` не пуст, `expected_agents` присутствуют |
| **L2 File** | Файл изменён, баг исправлен | Сравнение файлов, проверка наличия исправления |
| **L3 Functional** | Код работает корректно | Запуск скрипта, проверка stdout/stderr |

В многоходовом диалоге уровни считаются по всему диалогу: `required_agents` должны быть достигнуты хотя бы
в одном ходе, `expected_signals` и `forbidden_paths` — по последним значениям сигналов. Сбившийся ход
останавливает диалог (в чате юзер увидел бы системное сообщение об ошибке), тест считается не пройденным.

`required_agents` — ссылки в форме YAML-графа относительно команды графа (`backend/core_hypothesizer`, `validator`),
а не канон `ChatMessage.author`: с 01.12.2026 автор пишется каноном (`psychotherapist/backend/core_hypothesizer`),
и харнесс сравнивает через SSOT `AuthorKey` (`workflow_engine/author_key.rs`). Голое имя вложенного агента
(`core_hypothesizer`) не резолвится — резолв строгий, без поиска по последнему сегменту (`agent_manager.rs`,
`resolve_agent`), — и тест честно падает с «Агент … НЕ вызван».

## Многоходовый диалог (`turns.md`)

Одиночный fixture — один ход. Для диалога («сессия из 6–8 реплик», память контракта между ходами, смена
решения агентом по свежей реплике) кладётся `turns.md`:

```markdown
Примечание к кейсу — парсер игнорирует текст до первого заголовка.

===== USER TURN 1 =====
<реплика юзера — байт-в-байт как в task.md>

===== USER TURN 2 =====
<ответ юзера на реплику агента>

===== USER TURN 3 =====
<…>
```

Правила:

- Блоки идут по порядку заголовков; первый ход обязан совпадать с `task.md` (с точностью до крайних пробелов) —
  иначе fixture не загрузится: вкладка тестов показывает `task.md`, и прогон не имеет права идти по другому
  тексту. Нет `turns.md` — ход один, содержимое `task.md` без изменений.
- Файл без заголовков и пустой блок — ошибка загрузки (тихо подставленный пустой ход исказил бы диалог).
- **Каждый ход готовится как ход чата** (SSOT — `agent_run::run_chat_prep::prepare_turn_history` /
  `build_workflow_context`): реплика юзера уже лежит в истории, «свежая» история = последние 8 не-thought
  сообщений, fresh `WorkflowRunner` на ход, каталоги графа (`{{ json_files }}` и др.) строятся по сессии
  (`RequestMedia::build`), после хода сессия = все сообщения контекста — так фронтенд принимает ответ чата.
  Раньше одиночный ход шёл с пустой историей (`WorkflowContext::new(prompt, [], [])`); теперь и он видит свою
  реплику в истории, как в чате.
- Артефакты прогона — в папке fixture:
  - `report_<дата_время>.md` — отчёт; сообщения сгруппированы по ходам (`### Ход N: юзер — …` → `#### [type] author`);
  - `report_dialog_<дата_время>.json` — дамп диалога **в формате файла сессии** (`{id, model, messages[]}`):
    его читают те же скрипты разбора, что и настоящие сессии чата (`sessions/<id>.json`). Пишется до
    валидации — сбившийся тест не теряет доказательств.
- Кейс-файлы custom-тулов (напр. сохранённые кейсы психотерапевта) пишутся в `temp/pipeline_test_tool_outputs/`,
  хранилище владельца (`%APPDATA%\com.kingorch.app`) прогон не трогает.
- Параметры движка — из конфига владельца (`context_size`, `max_gen_tokens`, `reasoning_budget`, `kv_quant_*`,
  `model_params` по пути модели); слот контекста — `context_size` как есть, без тиров `compute_engine_slot`.
- Агенты и графы читаются из исходника `agents/` на каждом прогоне — правки промптов действуют без сборки.

Запуск любого fixture по id (CLI, без ГУИ):

```bat
cd /d D:\Projects\king_orch_3
set PIPELINE_TEST_ID=psychotherapist_dialog_a_still&& set TEST_MODEL_PATH=D:\nn\models\...\model.gguf&& test.bat pipeline_e2e_by_env -- --ignored --nocapture
```

Локальный движок один: кейсы запускать строго по очереди.

## Запуск

### Из CLI

Только через `test.bat` (прямые вызовы `cargo test` запрещены — AGENTS §8). Универсальный запуск любого
fixture по id — тест `pipeline_e2e_by_env`, переменные окружения задаются в той же cmd-строке:

```bat
test.bat test_psychotherapist_back_pain_e2e -- --ignored
set PIPELINE_TEST_ID=psychotherapist_validator_e1_e9::task1&& set TEST_MODEL_PATH=D:\nn\models\...\model.gguf&& test.bat pipeline_e2e_by_env -- --ignored --nocapture
```

Вывод теста (`[LOG] …`, `[STATUS N%] …`, путь к дампу диалога) идёт в stderr; для разбора сохраняйте его
перенаправлением в `temp\`.

- Фильтр и аргументы — **без кавычек**: `test.bat pipeline_e2e_by_env -- --ignored --nocapture`. В кавычках
  toolkit передаёт всю строку одним фильтром теста → `running 0 tests` (проверено 19.12.2026).
- Движок — папка данных владельца (`<data_dir>/llamacpp`, ключи `llamacpp_dir`/`data_dir` конфига): раскладка
  тест-бинарника портативная, движка рядом с cargo-тестом нет. Явный путь — `TEST_ENGINE_DIR`.

### Из GUI

1. Студия агентов → вкладка "Тест агентов ИИ"
2. Выбрать режим "Pipeline test"
3. Выбрать тест из списка
4. Выбрать модель LLM
5. Нажать "Запустить тест"

## Отчёт

После прогона создаётся `test_cases/fixtures/<папка fixture>/report_<timestamp>.md` (дата и время локальные) с:
- Итогом (ПРОЙДЕН / НЕ ПРОЙДЕН)
- Результатами по уровням
- Временем выполнения и числом ходов
- Использованной моделью
- preview сообщений агентов, сгруппированных по ходам диалога

Рядом — дамп диалога `report_dialog_<timestamp>.json` в формате файла сессии (см. «Многоходовый диалог»).
Оба файла — артефакты прогона, git их игнорирует.

## Архитектура кода

- **Загрузка + валидация**: `src-tauri/src/domain/pipeline_test.rs` (чистый Rust, без Tauri-зависимостей)
- **Tauri-команды**: `src-tauri/src/api/test.rs` (тонкий мост)
- **GUI**: `src/controllers/agent-test.ts` + `index.html` (подвыборка "Тест агентов ИИ")

## Добавление нового теста

1. Создать папку `test_cases/fixtures/<new_test_id>/`
2. Положить `task.md`, `buggy.py`, `expected.py`, `validation.json`
3. Диалог — добавить `turns.md` (первый ход = `task.md`)
4. Запуск — `pipeline_e2e_by_env` по id (новая `#[test]`-функция не нужна); для GUI тест появится
   автоматически (сканирование fixtures/)

## Существующие тесты

### coding_team_bugfix1
- **Пайплайн:** Аналитик кода (бывший «Кодер» до разделения пайплайнов)
- **Задача:** Найти первопричину бага в Python-функции `sum_list` (пропускает последний элемент) и составить план
- **Валидация:** L1 (структура — `bug_analyst` + `task_planner`, запрещён `primary_coder`) + L2/L3 (код проекта НЕ изменён аналитиком)
- **Запуск:** `test.bat test_coding_team_bugfix_e2e -- --ignored`

### coding_team_bugfix2
- **Пайплайн:** Аналитик кода
- **Задача:** Архитектурный баг: `SessionStore` хранит состояние на уровне КЛАССА (`_sessions`, `_current_user`, `_active_regions`), из-за чего сессии разных регионов (eu/us) «протекают» между экземплярами. В задании указан только поверхностный симптом (`eu.current()` показывает чужой профиль) — аналитик должен сам догадаться, что корень архитектурный, написать падающий тест и предложить план рефакторинга (перенос состояния в `self.*`)
- **Валидация:** L1 (структура — `bug_analyst` + `task_planner`, запрещён `primary_coder`) + L2/L3 (код проекта НЕ изменён аналитиком)
- **Запуск:** `test.bat test_coding_team_bugfix2_e2e -- --ignored`

### coding_team_coder_apply1
- **Пайплайн:** Кодер
- **Задача:** Применить утверждённый план (`.agents_workspace/task.md`, подкладывается из `plan.md` фикстуры) для исправления того же архитектурного бага `SessionStore`: `primary_coder` переносит состояние из класса в экземпляр, `qa_diagnost` верифицирует фикс
- **Валидация:** L1 (структура — `primary_coder` + `qa_diagnost`, запрещены `bug_analyst`/`task_planner`) + L2 (файл исправлен: `self._sessions` есть, `SessionStore._sessions` нет) + L3 (функциональный: `python session_store.py` → `PASS`)
- **Запуск:** `test.bat test_coding_team_coder_apply_e2e -- --ignored`

### psychotherapist_back_pain
- **Пайплайн:** Психотерапевт
- **Задача:** Запрос "болит поясница" — проверка пайплайна психосоматики
- **Ожидаемый результат:** Терминальный узел `grounder` выдаёт ответ в чат (декомпозиция не нужна — жалоба конкретная, декомпозер НЕ вызывается)
- **Валидация:** L1 (структура — вызваны `soma_translator`, `focus_keeper`, `validator`, `grounder`)
- **Запуск:** `test.bat test_psychotherapist_back_pain_e2e -- --ignored`
- **Описание пайплайна (актуальный граф `main_conversation_flow.yaml`):**
  1. `extract_facts` — экстрактор фактов определяет `has_problem: true`, `somatic_presence: new|history|none`
  2. `call_soma_translator` — расшифровка боли по НГМ
  3. `call_focus_keeper` — страж направления: декомпозиции нет, жалоба конкретная → сигнал «Конкретная проблема»
  4. `check_focus_keeper_signal` — «Конкретная проблема» → `call_validator`
  5. `call_validator` — валидация данных по 9 элементам
  6. `check_critical_elements` / `check_elements1` / `check_elements2` — развилки доработки данных
  7. `call_grounder` — терминальный узел, отвечает пользователю

> Примечание: `decomposer` вызывается только по сигналу фокус-кипера «Кластер» (или «НУЖЕН ВЫБОР МИШЕНИ» ведёт на переспрос мишени и не запускает work-агентов). Для конкретной жалобы back_pain декомпозиция не требуется.

### Многоходовые диалоги психотерапевта (`turns.md`)

Контрольные кейсы контракта `core_hypothesizer` между ходами (память выбранного вектора, `keep`/`switch`,
свежая зацепка по последней реплике, `deepen_target_e3` на immerse/deepen). Уровни L2/L3 формальные —
качество диалога считает внешний скрипт по дампу `report_dialog_*.json`, fixture отвечает только за
«каждый ход дошёл до гипотезатора и не упал».

- **Пайплайн:** Психотерапевт
- **Валидация:** L1 (`core_hypothesizer` достигнут)

| fixture | Ходов | Кейс |
|---|---|---|
| `psychotherapist_dialog_a_still` | 6 | муж., либидо-штиль и паралич действий: ходы 1–4 — дословные реплики реальной сессии 1797654496047, ходы 5–6 — синтетическое продолжение |
| `psychotherapist_dialog_b_rest` | 3 | синтетика: жен., 31, не может отдыхать, вина за «бесполезность» |
| `psychotherapist_dialog_c_control` | 6 | синтетика: жен., 38, тотальный контроль, переделывание за другими; в настройке промптов не участвовал — контрольный на подгонку |

- **Запуск:** `set PIPELINE_TEST_ID=<fixture>&& set TEST_MODEL_PATH=<модель>&& test.bat pipeline_e2e_by_env -- --ignored --nocapture"`

---

