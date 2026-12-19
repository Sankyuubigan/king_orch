export interface ChatMessage {
    id?: string;
    type: 'message' | 'thought' | 'signal';
    content: string;
    sub_calls?: SubCall[];
    author?: string;
    author_name?: string;
    model?: string;
    time_sec?: number;
    attachments?: Attachment[];
    phase?: 1 | 2;
}

export interface SubCall {
    agent_name: string;
    prompt: string;
    response: string;
    time_sec: number;
    tool_calls: ToolCallInfo[];
    thinking?: string;
}

export interface ToolCallInfo {
    tool_name: string;
    arguments: string;
    result: string;
}

export interface ModelParams {
    temperature: number;
    top_k: number;
    top_p: number;
    min_p: number;
    repetition_penalty: number;
    presence_penalty: number;
    dry_multiplier: number;
    dry_base: number;
    dry_allowed_length: number;
    dry_penalty_last_n: number;
    xtc_probability: number;
    xtc_threshold: number;
}

/**
 * Запись каталога entry points (результат команды `get_agents`).
 * Каталог возвращает ВСЁ, что лежит в `agents/` — без фильтрации по видимости:
 * что показывать пользователю решает `store.agentVisibility`.
 */
export interface AgentEntry {
    id: string;
    name: string;
    description: string;
    entry_type: 'agent' | 'workflow';
    /** Папка-команда верхнего уровня (`coder`, `psychotherapist`…) или null для корня. */
    folder?: string | null;
    /** Путь относительно `agents/`, например `coder/primary_coder.md`. */
    rel_path: string;
    /**
     * Абсолютный путь файла на диске — для подсказки при наведении на агента
     * в списке чата. Опционально сознательно: ручные литералы в тестах и старых
     * моках могут его не знать; UI обязано переживать отсутствие (fallback —
     * показать `rel_path`).
     */
    source_path?: string;
    /** `graph` — узел workflow-графа, `agent` — самостоятельный legacy-агент. */
    role: 'graph' | 'agent';
    /**
     * Решение АВТОРА агента: предлагать ли его в каталоге «Доступные агенты».
     *
     * Источник — `visible` из frontmatter `.md` или из корня YAML-графа. Опционально
     * сознательно: отсутствие поля = виден (дефолт backend'а), а ручные литералы
     * `AgentEntry` в тестах и старых моках не обязаны знать про это поле.
     * Единственное место, где флаг превращается в решение о показе, — `utils/agent-visibility.ts`.
     */
    visible?: boolean;
    /**
     * Сколько групп графа реально схлопывается в Fused (0 у `.md`-агентов).
     *
     * Единственный предикат показа тумблера режима в чате: переключать нечего,
     * если схлопывать нечего, и показывать пустой переключатель значило бы
     * обещать пользователю несуществующий выбор. Считает бэкенд теми же
     * правилами, что и рантайм.
     */
    fusable_groups?: number;
}

export interface ChatResponse {
    text: string;
    sub_calls: SubCall[];
    messages: ChatMessage[];
}

export interface SessionMeta {
    id: string;
    title: string;
    updated_at: number;
    created_at: number;
}

export interface ThoughtMenuCallbacks {
    onDeleteThoughts: (assistantUid: string | null, thoughtUids: string[]) => void;
    onCloneFromThoughts: (assistantUid: string) => void;
}

export interface TestCaseDef {
    input_data: string;
    right_answer_context: string;
}

export interface SingleTestResult {
    input_data: string;
    right_answer_context: string;
    responses: Record<string, string>;
}

export interface PipelineTestInfo {
    id: string;
    workflow_name: string;
    model_path: string;
    source_file: string;
    timeout_sec: number;
}

export interface LevelResult {
    passed: boolean;
    details: string[];
}

export interface PipelineTestResult {
    test_id: string;
    model_name: string;
    workflow_name: string;
    duration_ms: number;
    level1_structure: LevelResult;
    level2_file: LevelResult;
    level3_functional: LevelResult;
    overall_passed: boolean;
    messages: { author: string; content_preview: string; msg_type: string }[];
    report_path: string | null;
    /** Число ходов диалога (fixture `turns.md`; 1 — классический одиночный ход). */
    turn_count?: number;
    /** Дамп диалога в формате файла сессии (`report_dialog_<ts>.json` в папке fixture). */
    dialog_path?: string | null;
    /** Пиковая память за прогон, МБ (null — замер не вёлся). */
    ram_peak_mb?: number | null;
    vram_peak_mb?: number | null;
    /** VRAM Δ: пик минус база до запуска движка — сравнимая между моделями величина. */
    vram_delta_mb?: number | null;
}

/** Результат одного прогона кастомного промпта на одной модели (run_custom_prompt_test). */
export interface CustomPromptResult {
    model_name: string;
    agent_id: string;
    response: string;
    error: string | null;
    duration_ms: number;
    ram_peak_mb: number | null;
    vram_peak_mb: number | null;
    vram_delta_mb: number | null;
    messages: { author: string; content_preview: string; msg_type: string }[];
}

/** Метка сохранённого сводного отчёта (list_test_reports) для просмотрщика. */
export interface TestReportMeta {
    file_name: string;
    path: string;
    /** "custom" (кастомный промпт) | "pipeline" (батч фикстуры). */
    kind: 'custom' | 'pipeline';
    label: string;
    created_ms: number;
}

export interface Attachment {
    file_name: string;
    mime_type: string;
    data_base64?: string;
    file_path?: string;
    is_dir?: boolean;
}

export interface AttachmentMetadata {
    file_name: string;
    mime_type: string;
    file_path: string;
    is_dir: boolean;
    size: number;
}

export interface DragDropPayload {
    type: "enter" | "over" | "drop" | "leave";
    paths?: string[];
    position?: { x: number; y: number };
}

export interface CatalogEntry {
    name: string;
    download_url: string;
    mmproj_url?: string;
    tokenizer_id?: string;
    uncen?: boolean;
    vision?: boolean;
    audio?: boolean;
}

/// Статичные разделы, открываемые вкладками типа "section".
export type TabSection = 'sessions' | 'agent-studio' | 'settings' | 'logs' | 'engines';

/// Вкладка рабочей области (браузерный UI). `chat` — 1:1 с файлом сессии.
/// Собственного имени у вкладки нет: заголовок `chat` — это `title` сессии на диске.
export interface AppTab {
    id: string;
    type: 'main' | 'chat' | 'section' | 'webview';
    sessionId?: string | null;
    section?: TabSection | null;
    url?: string | null;
    title?: string | null;
}