# 🏗 Архитектура King Orch

Этот файл — навигационная карта для AI-агентов и разработчиков.

## Иерархия системы

Система состоит из **5 слоёв** (от верхнего к глубокому):

1. **Контроллеры** (Бизнес-логика UI)
2. **Сервисы** (Мосты к Tauri IPC)
3. **UI-компоненты** (Чистый рендеринг DOM)
4. **Утилиты** (Вспомогательные функции)
5. **Бэкенд (Rust)** — 3 подслоя с дверями:
   - 5.1. **API** (Tauri-команды) ← фасад `api/mod.rs`
   - 5.2. **Домен** (Оркестратор, Парсеры, Агенты) ← фасад `domain/mod.rs`
   - 5.3. **Инфраструктура** (LLM, Сессии, MCP, Сеть) ← фасад `infra/mod.rs`

**Ядро (Core)** — 3 файла (Store, EventBus, Main), пронизывающие фронтенд.

---

## 🚪 Принцип дверей

Каждый модуль имеет **файл-дверь** — единственную точку импорта для других модулей:

| Слой | Дверь (Фронтенд) | Дверь (Бэкенд) |
|------|:-:|:-:|
| UI | `src/ui/index.ts` | — |
| Сервисы | `src/services/index.ts` | — |
| Утилиты | `src/utils/index.ts` | — |
| Контроллеры | `src/controllers/index.ts` | — |
| API | — | `src-tauri/src/api/mod.rs` |
| Домен | — | `src-tauri/src/domain/mod.rs` |
| Инфра | — | `src-tauri/src/infra/mod.rs` |

**Правило:** Модуль может импортировать из другого модуля ТОЛЬКО через его дверь. Прямой импорт из «кишок» запрещён.

---

## 🧱 ЯДРО (Frontend Core)

### Store (`src/store.ts`)
Общеприкладной стейт: вкладки (`tabs`/`activeTabId`) и каталоги (модели, агенты,
комбо 9Router). **Чат-стейт (история/сессия/стриминг/обработка) НЕ хранится здесь** —
он живёт в `ChatTabState` каждой чат-вкладки (вкладок может быть несколько, и
обработка в них параллельна). Глобального флага «идёт обработка» нет: единственный
флаг — per-tab `ChatTabState.isProcessing`. Store остаётся единым источником для
всего, что не привязано к вкладке.

### EventBus (`src/events.ts`)
Шина событий. Контроллеры НЕ импортируют друг друга — общение через `bus.emit()` / `bus.on()`.

### Main (`src/main.ts`)
Тонкий бутстраппер. Создаёт `TabController`, разделы и студию агентов, регистрирует
`initChatEventRouter()`, восстанавливает вкладки из конфига. Импортирует контроллеры
через `./controllers` (дверь).

---

## ⚙️ СЛОЙ 1: КОНТРОЛЛЕРЫ

### TabController (`src/controllers/tabs.ts`)
Браузерные вкладки рабочей области. Создание (кнопка «＋», main → chat при первом вводе),
закрытие (**последняя вкладка → авто-новая `main`**), drag по оси X, ПКМ-меню,
глобальное меню по кнопке `☰` в отдельной правой зоне полосы (Новая вкладка, глобальные
разделы приложения и Web UI 9Router), персист в `app_config.json` (`set_tabs`/`active_tab`).
Разделы (История/Настройки/Логи) — singleton-вкладки (sessions/logs);
settings/engines — дубли делят один живой DOM-узел (клонов нет, привязки контроллеров целы),
навигация из «Настройки» — in-place (`openSectionInPlace`); инвариант видимости —
`clearWorkspaceActive` гасит всё + поднимается ровно один (`activate` самопроверяется в лог).
«Студия агентов» — НЕ singleton: разметки в `index.html` у неё нет, экземпляр на каждую
вкладку создаёт фабрика `controllers/studio-page.ts` (`createAgentStudioTab`, хук
`createStudioTab` у `TabController`). Вкладка владеет своим DOM, своим графом, своим
открытым файлом и своим undo; `activate()` поднимает её суб-вкладку, `closeTab`/`resetEntries`
зовут `dispose()`. В полосе такие вкладки различаются номером («Студия агентов 2»).
Закрытие вкладки с идущей генерацией — только по подтверждению
(`confirmDialog`): ход продолжается на бэкенде и сохранится в сессию.
Раздел «Движки» (`#view-engines`) — плашки llama/image-engine из настроек. Восстановленные
сессии загружаются лениво при активации вкладки, а тяжёлые web components материализуются
при открытии раздела. webview-вкладка — iframe 9Router.
Module-scope helper'ы:
`getActiveChatController()` (активная чат-вкладка для других контроллеров) и
`getChatControllerForSession(sessionId)` (роутер событий и копирование живой истории).

### ChatController (`src/controllers/chat.ts`)
Управление ОДНОЙ чат-вкладкой: отправка LLM, рендеринг, автосохранение, стриминг.
Содержит `ChatTabState` (пер-tab стейт с флагом `isProcessing`) и публичные методы-
роутеры событий движка (`onProgress`/`onStatus`/`onStreamChunk`/`onAgentThought`/...).
Хук `hooks.onBecameChat(sessionId)` — вкладка main стала chat.
**Параллельная обработка:** глобального синглтона «активной обработки» больше нет.
Вкладки отправляют независимо; бэкенд параллелит облачные ходы и ставит локальные
в очередь (гейт движка), события приходят с `sessionId`. Guard'ы в методах-роутерах
не нужны — доставку по сессии делает `getChatControllerForSession` в chat-router.
**Индикатор обработки** (`ui/processing-indicator.ts`): вместо горизонтального
прогрессбара — строка «SVG-спиннер + статус + маячок + таймер» в потоке сообщений
(`chat-history`, визуально последняя через CSS `order`), per-tab. `onProgress` — только
heartbeat сторожа (проценты больше не отображаются: полосы были фейковыми);
`onStatus` обновляет текст и пульсует; видимый стрим-чанк гасит строку, новый
статус возвращает. Жизненный цикл — строго в `setProcessingState` (единственная
точка освобождения для успеха/отказа/стопа/сторожа). «Стоп» шлёт
`stop_processing { sessionId }` — отменяет ход только своей сессии.

### ChatRouter (`src/controllers/chat-router.ts`)
Регистрирует глобальные Tauri-события (`listen(...)`) ОДИН раз: `progress`, `status`,
`stream_chunk`, `stream_reset`, `subcall_done`, `agent_thought`, `agent_tool_call`,
`engine_mode`, `tool_permission_request`, `vram_notice`, `downloader:progress`.
Каждое событие чата несёт `sessionId` в payload — роутер доставляет его через
`getChatControllerForSession(sessionId)` в контроллер ЭТОЙ вкладки (чужая/закрытая
сессия игнорируется). `tool_permission_request` и `vram_notice` — глобальные модалы
мимо чат-контроллера (плашки разрешений — FIFO-очередь в `ui/permission.ts`).
Подписка на `cloud-routers-chunk` удалена: команда `chat_completion` плагина хостом
не вызывается, облачный стрим чата идёт через бэкенд (`stream_chunk` с sessionId).

### SettingsController (`src/controllers/settings.ts`)
Конфигурация, параметры моделей, скачивание. Читает активную вкладку через
`getActiveChatController()?.modelSelectValue`. Вызывает `invoke()` напрямую (нет сервисной обёртки).

### SessionController (`src/controllers/sessions.ts`)
Список сессий, удаление, копирование. Работает через `../services` (дверь). Открытие
сессии — через `bus "session:open"` (TabController создаёт/фокусирует чат-вкладку).

### GraphController (`src/controllers/graph.ts`)
Визуализация workflow-графов на Drawflow. Загружает/сохраняет YAML workflow через Tauri-команды.

**Undo/Redo (Snapshot-based):** Перед каждой мутацией (`addNode`, `renameNode`, `toggleNodeDisabled`, `clearEditor`, `beginEdgeReconnect`, sidebar `change`-обработчики, закрытие сайдбара, начало Drawflow-native connection drag, начало перетаскивания одной ноды (mousedown на теле ноды), multi-drag, успешный edge reconnect) вызывается `saveCheckpoint()`, которая сохраняет глубокую копию `drawflow.Home.data` в `undoStack[]` (макс 50). Snapshots содержат только `.data` — zoom/pan viewport не участвует. Undo (Ctrl+Z) и Redo (Ctrl+Shift+Z) очищают редактор и пересоздают состояние через `editor.import()` с флагом `isRestoring: true` для подавления лишних событий.

**Dirty state:** Флаг `isDirty` — `true` при любой мутации (там же где snapshot), `false` после `handleSave()` или `handleOpen()`. После Undo/Redo сравнивается JSON текущего состояния с `pristineSnapshot` (слепок при последнем save/load) для корректного определения изменений. Визуально: зелёный/красный кружок рядом с именем файла в тулбаре.

**Точка входа графа (`entry`):** Поле `WorkflowDef.entry` (верхний уровень YAML) — id ноды, с которой начинается прогон. Входом может быть **только** нода типа `user_message`: это проверяет `parser::resolve_entry` (единственный резолвер, им пользуются и `load_workflows`, и `run_workflow`), а `save_workflow` отказывает в записи при нарушении. Назначить входом другую ноду нельзя ни в редакторе, ни вручную в YAML — такое состояние не загружается, вместо того чтобы молча стартовать не с текста пользователя.

`currentEntryNodeId` — единственное состояние контроллера; производные от него: бейдж «🚪 ВХОД ГРАФА» в теле ноды (`node-html.ts`), пометка входа в инспекторе (`panel-part.ts`), seed авто-раскладки (`layout.ts`). `resolveEntryForEditor` — единственная точка вывода в редакторе: объявленное `entry` (если оно действительно `user_message`) → единственная нода `user_message` → `null`. Фолбэка «единственный корень графа» нет намеренно: корень может оказаться `llm_worker`, и такой файл загрузился бы, но текст пользователя в граф не попал бы.

`INPUT_COUNT` (`constants.ts`) — единственный источник правды о числе входных портов. У `user_message` их 0, поэтому нода-источник не может получить входящее ребро: ни через `addNode`/`pasteNode`, ни при восстановлении из YAML (`canReceiveEdge` в `switch-logic-part.ts` + диагностика `EDGE_INTO_SOURCE_NODE`). `handleSave` **не сохраняет** файл, если точку входа вывести не из чего — вместо записи графа, который движок не запустит.

**Node ID lifecycle:** Узлы Drawflow имеют единственный идентификатор — `data.id`, который совпадает с ключом в `drawflow.Home.data`. При переименовании ноды через сайдбар (`ge-node-id`) вызывается `renameNode(oldKey, newKey)`:
- Запись перемещается под новый ключ в хеше
- Обновляются все `conn.node` в `inputs[]`/`outputs[]` всех нод
- Обновляются target-ссылки в data динамических нод (`cases_priority[].to`, `default`, `sequential_to`, `true_to`, `false_to`)
- Обновляются DOM `id` и SVG CSS-классы соединений
- Вызывается `updateConnectionNodes` для перерисовки путей

В `handleSave()` добавлена валидация: если `edge.from` или `edge.to` не существует среди `nodes[].id` — показывается **красный тост** и `console.error` с JSON битых рёбер.

---

## 🌉 СЛОЙ 2: СЕРВИСЫ

### SessionService (`src/services/SessionService.ts`)
Единственный шлюз для Tauri-команд работы с сессиями.

### ModelService (`src/services/ModelService.ts`)
Параметры моделей и каталог. (Сейчас не используется контроллерами — SettingsController вызывает invoke напрямую.)

---

## 🎨 СЛОЙ 3: UI-КОМПОНЕНТЫ

Чистые функции. На входе — данные, на выходе — DOM-элементы.

- **Render** (`src/ui/render.ts`) — сообщения, мысли, сабагенты, инструменты
- **ImageAttachment** (`src/ui/image-attachment.ts`) — картинка сообщения по сохранённому пути или legacy base64, кнопка сохранения и открытие просмотра
- **FileAttachment** (`src/ui/file-attachment.ts`) — карточка документа (.xlsx/.csv/.pdf и прочие не-image/не-video вложения): файл на диске → 📂 «Показать в проводнике» (клик по карточке или кнопке), только base64 → ⬇ сохранение
- **File drop** (`src/controllers/chat-router.ts`, `src/controllers/chat.ts`) — нативный Tauri drag-and-drop из Проводника; файлы и папки сохраняются как прямые пути, картинки читаются для превью, а байты для LLM создаются на границе отправки
- **ImageViewer** (`src/ui/image-viewer.ts`) — полноэкранный просмотр картинки с закрытием по крестику, клику мимо и Esc
- **MessageMenu** (`src/ui/message-menu.ts`) — контекстное меню сообщения
- **WorkspaceMenu** (`src/ui/workspace-menu.ts`) — глобальное меню кнопки `☰`, popup в `document.body`
- **ThoughtsBlock** (`src/ui/thoughts-block.ts`) — раскрывающийся блок мыслей
- **Confirm** (`src/ui/confirm.ts`) — модал подтверждения
- **Toast** (`src/ui/toast.ts`) — всплывающие уведомления

---

## 🛠 СЛОЙ 4: УТИЛИТЫ

- **Markdown** (`src/utils/markdown.ts`) — конвертация MD → HTML
- **Types** (`src/types.ts`) — глобальные TypeScript-интерфейсы, включая `AgentEntry` (id, name, description, entry_type, folder, rel_path, role)
- **Agent visibility** (`src/utils/agent-visibility.ts`) — единственный источник правды о том, какие entry points показывать: `store.agentVisibility` (порядок = порядок в списке чата). Панель выбора — `src/controllers/agent-picker.ts`
- **Model options** (`src/utils/model-options.ts`) — сборка списка моделей: локальные `.gguf` + optgroup «Облачные роутеры». Политика видимости облачных роутеров живёт в `HIDDEN_CLOUD_ROUTERS` (см. ниже).

### ☁️ Облачные роутеры: Gateway вместо 9Router

Плашка «Облачные модели» в настройках — веб-компонент `<cloud-routers-panel>` из
плагина `@my-tauri-plugins/plugin-cloud-routers`. В `index.html` он объявлен с
атрибутом `routers="gateway"`: панель показывает только вкладку Gateway (она
же дефолтная).

В списке выбора моделей чата (`src/utils/model-options.ts`) облачные опции строятся
из `store.cloudRouterCombos`; скрытие роутеров — единая политика
`HIDDEN_CLOUD_ROUTERS = {"9router"}` — одинаково для desktop и mobile. В optgroup
«Облачные роутеры» остаётся только `gateway:`.

**Кандидат на удаление: 9Router.** Скрыт 05.12.2026 по решению владельца: Gateway
полностью его заменяет. Код плагина и префикс `9router:` сохранены для
обратимости — сохранённые старые модели остаются облачными (`isCloudModelPath`)
и дают честную ошибку на запросе, а не теряются/падают. Удаление кода 9Router —
отдельной задачей в будущем (не в этой поставке).

---

## 🦀 СЛОЙ 5: БЭКЕНД (Rust)

### Подслой 5.1: API (`src-tauri/src/api/`)

**Дверь:** `api/mod.rs` — реэкспортирует команды и `AppState`

| Файл | Команды | Зона ответственности |
|------|---------|---------------------|
| `config.rs` | `get_config`, `set_config_value`, `set_last_model`, `set_theme` | Чтение/запись конфигурации; `get_config` читает JSON через `spawn_blocking`, без анализа GGUF |
| `sessions.rs` | `get_sessions`, `load_session`, `save_session`, `delete_session`, `rename_session`, `open_session_folder` | CRUD сессий |
| `models.rs` | `get_models_catalog`, `get_model_params`, `set_model_params`, `reset_model_params`, `add_model` | Параметры моделей и каталог |
| `agents.rs` | `get_agents` | Загрузка списка entry points (.md + YAML) |
| `graph.rs` | `read_workflow_file`, `save_workflow` | Чтение YAML workflow (с диагностикой целостности) и запись обратно |
| `chat.rs` | `chat_request`, `stop_processing`, `get_prompt_preview` | Главный цикл чата + Live-превью токенов |

### Подслой 5.2: Домен (`src-tauri/src/domain/`)

**Дверь:** `domain/mod.rs` — реэкспортирует `run_chat`, `AgentEntry`, `AgentProfile`, `load_entry_points`, `build_system_prompt`, `load_agents`, а также workflow-контракт `load_workflows`, `find_workflow_by_stem`, `resolve_entry`, `WorkflowDef`, `NodeType`

| Файл/Модуль | Зона ответственности |
|-------------|---------------------|
| `orchestrator/mod.rs` | Главный цикл: парсинг ответа LLM, вызов сабагентов/инструментов, рекурсивный `run_agent_node()`, built-in `get_agent_report`. В legacy .md режиме вся история non-thought сообщений inject'ится в `llm_messages` как отдельные ChatMessage. **Точка входа `run_chat()` автоматически определяет: запускать workflow YAML или legacy `run_agent_node()`** |
| `orchestrator/prompt.rs` | Сборка системного промпта, инструкция по `get_agent_report` вместо рендера состояния |
| `orchestrator/runtime.rs` | Загрузка и запуск MCP-серверов, раскрытие `code_read`/`code_write`/explicit-тулов из `agent.tools` (`agent_code_tool_schemas`) |
| `orchestrator/dispatch.rs` | Диспетчеризация инструментов. Нативные ветки (до MCP), каждая с **capability-проверкой** (тул должен быть выдан в промпт — defense-in-depth): код-тулы (`is_tool_granted` → `execute_tool`), media/image/video, excel (`execute_excel_tool` с allow-read гейтом источников) |
| `workflow_engine/mod.rs` | **Графовый движок маршрутизации.** Исполняет YAML-графы (workflows). Точка входа — `run_workflow()` |
| `workflow_engine/parser.rs` | Парсинг YAML workflow файлов, структуры `WorkflowDef` (включая `entry` — точку входа), `NodeDef`, `EdgeDef`, `resolve_entry`, поиск по `file_stem` |
| `workflow_engine/nodes.rs` | Исполнение узлов графа: `user_message` (точка входа, LLM не вызывается), `llm_worker`, `llm_fact_extractor`, `llm_freeform`, `system_condition`, `sub_workflow`, `switch`, `note` (pass-through), `return` |
| `workflow_engine/context.rs` | Контекст выполнения: проход `{{ template }}` переменных, хранение outputs узлов |
| `workflow_engine/fact_extractor.rs` | **Built-in** fact-экстрактор (не требует отдельного .md файла). Факты инжектятся runtime из YAML |
| `parsers.rs` | Распаковка JSON от LLM, очистка think-тегов |
| `agent_manager.rs` | Парсинг .md файлов агентов, обработка INCLUDE, каталог entry points (`load_entry_points`: id, name, description, entry_type, folder, rel_path, role). Исключает `archive/` на уровне сканера. Собирает поля frontmatter в `AgentProfile` |

### Подслой 5.3: Инфраструктура (`src-tauri/src/infra/`)

**Дверь:** `infra/mod.rs` — реэкспортирует типы и функции всех инфра-модулей

| Файл | Зона ответственности |
|------|---------------------|
| `llm.rs` | Управление движком llama.cpp как ОТДЕЛЬНЫМ ПРОЦЕССОМ (`llama-server.exe`, HTTP-инференс; приложение НЕ линкует llama.cpp нативно). Запуск/зачистка, `/health`/`/tokenize`/`/v1/chat/completions`, токенизация, генерация, сэмплирование, чтение GGUF, структура `ChatMessage` с полями `type`/`author`/`phase` (`1` — размышления, `2` — ответ). При падении сервера на старте ошибка переводится на человеческий язык модулем `startup_diagnosis.rs` плагина (полный тех. след — в лог приложения). Хелпер `push_report()` — добавление отчёта агента в массив `messages[]` сессии (история хранится целиком; фильтрация того, что уходит модели, — при сборке промпта). Детально: `global_ai_docs/desktop_rust_tauri/llama_cpp_engine.md` |
| `config.rs` | Структуры AppConfig/ModelParams, чтение/запись конфига, каталог моделей |
| `session_manager.rs` | Чтение/запись JSON-файлов сессий (единый массив `messages[]`) |
| `mcp_client.rs` | JSON-RPC клиент для MCP-серверов через stdin/stdout |
| `downloader.rs` | Скачивание .gguf файлов с прогрессом |
| `bin_downloader.rs` | Скачивание sidecar-бинарников (deno, yt-dlp) с распаковкой zip |
| `tools/` | **Нативные инструменты.** Кодинг: трейт `Tool` + реестр `all_tools()`: тонкие адаптеры (макрос `adapter_tool!`) над ядром `code-tools` (SSOT-реализация в `cross-app-plugins`; чтение/поиск/shell). `code_read`/`code_write` — фильтры по `is_readonly()`, explicit-имена добавляются к базе. Диспетчер только исполняет. Excel: `tools/excel/` — 6 тулов (`excel_inspect/read/apply/audit/render/convert`) над ядром `excel-tools` (SSOT в `cross-app-plugins`): правка .xlsx живыми формулами (umya-spreadsheet), QA-гейты формул, пересчёт/PDF через LibreOffice (опционально, ключ `libreoffice_path` в конфиге), артефакты в `<exe>/excel_outputs/<session_id>/`, allow-read гейт — только вложения пользователя и файлы своей сессии |
| `permissions.rs` | Система разрешений: `PermissionApprover` (auto-allow в корне для мутаторов, read-only авто везде, session-grants, pending-запросы). Тул-события → плашка в UI |

---

## 📊 Карта зависимостей

```
main.rs
  └→ api/ (дверь: api/mod.rs)
       ├→ domain/ (дверь: domain/mod.rs)
         │    ├→ workflow_engine/ (YAML графы — маршрутизация)
          │    │    ├→ parser.rs          — парсинг YAML, find_workflow_by_stem
         │    │    ├→ nodes.rs           — типы узлов (llm_worker, switch, ...)
         │    │    ├→ context.rs         — контекст, template-переменные
         │    │    ├→ fact_extractor.rs  — built-in экстрактор фактов (без .md)
         │    │    └→ mod.rs             — run_workflow() — вход в граф
        │    ├→ orchestrator/           — run_agent_node() (для .md агентов)
        │    │    ├→ dispatch.rs         — исполнение тулов + capability-проверка
        │    │    └→ runtime.rs          — MCP-загрузка + agent_code_tool_schemas
        │    ├→ parsers.rs
        │    └→ agent_manager.rs       — загрузка .md + YAML, load_entry_points()
        └→ infra/ (дверь: infra/mod.rs)
            ├→ tools/                   — адаптеры код-тулов (SSOT: code-tools)
            ├→ permissions.rs           — PermissionApprover, плашка
            ├→ mcp_client.rs            — JSON-RPC клиент MCP
            ├→ bin_downloader.rs        — sidecar-бинарники (deno, yt-dlp)
            └→ ...

Frontend:
main.ts
  └→ controllers/ (дверь: controllers/index.ts)
       ├→ ui/ (дверь: ui/index.ts)
       ├→ services/ (дверь: services/index.ts)
       └→ utils/ (дверь: utils/index.ts)
```

**Поток выполнения:**
```
User → Entry point (выбор пользователя в Настройках → «Агенты в чате»)
         ↓
    run_chat() проверяет: есть ли YAML workflow с file_stem == agent_id?
         ↓
     [Да] → workflow_engine::run_workflow()
           │          ├→ resolve_entry(workflow) — ТОЧКА ВХОДА обязательна.
           │          │   Поле `entry:` верхнего уровня. Фоллбэка на nodes[0] нет:
           │          │   порядок нод переписывает редактор при сохранении.
           │          ├→ user_message → нода-вход: {"text": <текст хода>}, LLM не вызывается
           │          ├→ llm_fact_extractor → fact_extractor.rs (built-in, текст берётся
           │          │   из `input` узла, т.е. из графа; возвращает JSON фактов)
           │          ├→ switch → приоритетная (cases_priority) или стандартная маршрутизация
           │          ├→ condition_check → бинарная проверка поля (true/false)
           │          ├→ sub_workflow → рекурсивный вызов другого YAML
           │          ├→ llm_worker → run_agent_node() для .md агента (история non-thought
           │          │   сообщений inject'ится автоматически, как в legacy)
           │          ├→ note → pass-through (визуальная заметка, не влияет на выполнение)
           │          └→ system_condition → Rust-side проверка (aggregate_and_output для вывода)
           │
     [Нет] → orchestrator::run_agent_node()
 │          └→ вся история non-thought сообщений inject'ится в llm_messages
 │             (автоматически — в workflow-режиме то же самое, {{ messages }} лишь дублирует её внутрь task)
```

**Точка входа графа — объявление, а не позиция.** Нода типа `user_message` —
единственный источник пользовательского входа: у неё 0 входных портов, поэтому
ребро INTO невозможно ни в YAML, ни на холсте. Движок стартует ровно от `entry`;
`load_workflows` пропускает файл без валидного `entry` с `log::error!`, поэтому
сломанный граф не выглядит рабочим до момента запуска. Редактор при этом старый
файл открывает (иначе его нечем починить) и показывает проблему диагностикой
`ENTRY_MISSING` / `ENTRY_TARGET_MISSING` / `USER_MESSAGE_NOT_ENTRY`.

Инвариант: `{{ user_message }}` ≡ `{{ nodes.<entry>.output.text }}` — обе подстановки
дают `sanitize_model_visible_text(context.user_message)`. Короткая форма оставлена
как сокращение, а не как второй источник правды.

**Конец ветки — отсутствие исходящих рёбер, сентинел `END` удалён из формата.**
Единый стандарт завершения ветки: терминальная нода без исходящих рёбер. Рёбра
`to: END` и END в полях маршрутизации (`default`, `true_to`/`false_to`,
`sequential_to`, `cases_priority[].to`) загрузчик отклоняет с точной локацией и
инструкцией (`parser::reject_end_sentinel`, паттерн невалидного `entry`). Редактор
старый файл открывает (его путь `read_workflow_file` парсит YAML напрямую, минуя
гейт) и показывает честную диагностику `END_SENTINEL_DEPRECATED`; ребро при
импорте на холст дропается, поэтому «Сохранить» выполняет миграцию файла.
Проверки `find_next_node` и guard очереди в `workflow_engine/mod.rs` остаются как
defense-in-depth.

### Live-превью токенов и VRAM

Счётчик под полем ввода (`controllers/chat.ts::updateTokenCounter`) показывает `токены / лимит (~МБ VRAM)` для выбранного entry point:

1. `get_prompt_preview(model_path, agent_id, message, history)` собирает сырую строку промпта:
   - **`.md`-агент** (`agent_id` найден в `load_agents`): системный промпт этого агента + история non-thought сообщений + текущее сообщение.
   - **Режим графа** (`agent_id` — это workflow): т.к. промпт выбирает узел графа, берётся **самый «тяжёлый» агент** — среди узлов `llm_worker` текущего графа выбирается агент с самым длинным системным промптом (`build_worst_agent_prompt`). Пиковая VRAM определяется одним LLM-вызовом (движок работает последовательно), поэтому worst-case = самый большой одиночный промпт. Sub-workflow узлы **не** раскрываются — считается только текущий граф. Граф без `llm_worker` → пустой системный промпт (учтётся только история + сообщение).
2. Фронт токенизирует строку (`countTokens`, HF-токенизатор).
3. `estimate_prompt_memory(...)` (команда плагина `tauri-plugin-llama-engine`, `engine::vram_estimate`) → `размер файла модели + KV-кэш`, где `effective_ctx = (prompt_tokens + max_gen + 128).min(context_size)`.

Прокси «по символам» для выбора худшего агента допустим для примерной оценки. В UI для графа в подсказке счётчика добавляется пометка «Оценка по самому тяжёлому агенту графа».

### Инструменты кодинга (Rust-ядро) и разрешения

Код-тулы — отдельный слой `infra/tools/` (SSOT-реестр), диспетчеризуются **до** MCP-поиска в `dispatch.rs`.

```
Агент вызывает {tool} (из all_tools — того, что выдано в промпт)
   ↓
dispatch.rs: is_code_tool_reference(tool)?
   ├─ НЕТ → MCP-поиск (мета-имя сервера) / builtin / ошибка
   └─ ДА  → is_tool_granted(all_tools, tool)?     (capability-проверка)
             ├─ НЕТ → "Ошибка: инструмент недоступен агенту" (defense-in-depth)
             └─ ДА  → execute_tool() → Tool::execute(args, ToolCtx)
                        ├─ read-only (is_readonly) → авто, любой путь
                        └─ мутатор (write/edit/bash/run_tests)
                              ├─ внутри workspace_root → авто + логирование
                              └─ вне корня → PermissionApprover.pending
                                    → EventBus PermissionRequest → плашка в UI
                                    → respond_permission(deny/allow_once/allow_session)
```

- **Grant (что видит агент)** = `agent_code_tool_schemas(agent)` (runtime.rs): `code_read` → только readonly, `code_write` → всё, явные имена → добавляются к read-only базе. Этот же список попадает в `all_tools` → и в промпт, и в проверку `is_tool_granted`.
- **Авто-откат правок (линт-гейт)** в хосте НЕ подключен: правка выполняется без автопроверки (ядро честно помечает); проверка синтаксиса — задача агента (CLI `code check` в agent-tools либо `code call run_tests cargo_check`).

**Запрещённые импорты:**
- ❌ `api/chat.rs → crate::infra::llm::ChatMessage` (кишки)
- ✅ `api/chat.rs → crate::infra::ChatMessage` (через дверь)
- ❌ `controllers/chat.ts → ../ui/render` (кишки)
- ✅ `controllers/chat.ts → ../ui` (через дверь)