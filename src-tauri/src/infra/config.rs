//! Полный конфиг приложения (`app_config.json`) — хостовый `AppConfig`.
//!
//! ## Разделение с движковым плагином (два файла, один SSOT на ключ)
//! Плагин `plugin-llama-engine` владеет движковыми ключами (models,
//! models_dir, model_params, mmproj_files, model_meta, llamacpp_dir,
//! engine_source, engine_variant) в СОБСТВЕННОМ общем файле
//! `%APPDATA%/llama-engine/app_config.json` (SSOT для всех хостов плагина).
//! Хост хранит хостовые ключи (last_model — выбор модели в чате, theme,
//! context_size, tabs, …) в своём `%APPDATA%/com.kingorch.app/app_config.json`.
//!
//! Стык: [`load_config`] читает хостовый файл и накатывает движковые ключи
//! из файла плагина (оверлей тем же лоадером, что читает панель моделей —
//! чат и плашка видят один список), а [`save_config_file`] вырезает
//! движковые ключи из хостового файла, чтобы вторая копия правды не могла
//! возникнуть снова. Запись движковых ключей хостом — только через
//! [`set_engine_dirs`]. Выбор модели (`last_model`) в движковом файле НЕ
//! участвует: он хостовый от и до — общий ключ плагина затирался другими
//! проектами (инцидент 13.11.26: KingOrch записал туда `gateway:...`, и
//! перевод в deedub молча умирал; 25.10.26: добавленная в панели модель
//! не появлялась в выпадашке чата из-за устаревшей хостовой копии).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tauri::AppHandle;

/// Единые движковые типы — из ядра llama-engine-core (SSOT, PRP 261128_0153
/// C3), чтоб хостовый `AppConfig` сериализовался в тот же JSON, что и
/// `EngineConfig` движка. Фасад plugin-llama-engine пробрасывает те же типы.
pub use llama_engine_core::engine::config::{ModelMeta, ModelParams};

use llama_engine_core::engine::config::{
    self as engine_config, EngineConfig,
};

/// Движковые ключи `EngineConfig` плагина — имена полей в JSON. Владелец —
/// общий файл плагина; в хостовом файле их быть не должно (strip на записи).
/// Выбора модели (`last_model`) в списке НЕТ — он хостовый от и до
/// (инцидент 13.11.26, см. доку модуля).
pub const ENGINE_KEYS: &[&str] = &[
    "models",
    "models_dir",
    "model_params",
    "mmproj_files",
    "model_meta",
    "llamacpp_dir",
    "engine_source",
    "engine_variant",
];

/// Одна вкладка рабочей области (браузерный UI). Сериализуется в `app_config.json`
/// как часть `AppConfig.tabs`. Типы: "main" (главная/новая вкладка), "chat"
/// (сессия чата — 1:1 с файлом сессии), "section" (Статика: история сессий,
/// студия агентов, настройки, логи), "webview" (встроенная страница, напр. 9Router).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TabState {
    pub id: String,
    #[serde(rename = "type")]
    pub tab_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "sessionId")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct AppConfig {
    /// Открытые вкладки рабочей области (браузерный UI). Пустые — на старте
    /// фронтенд создаёт одну главную вкладку.
    #[serde(default)]
    pub tabs: Vec<TabState>,
    /// id активной вкладки (если сохранённая вкладка была закрыта — фронтенд
    /// выбирает первую из списка).
    #[serde(default)]
    pub active_tab: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub last_model: Option<String>,
    #[serde(default)]
    pub last_agent: Option<String>,
    /// Какие entry points показывать в выпадающем списке агентов.
    ///
    /// ЕДИНСТВЕННЫЙ источник правды о ВЫБОРЕ ПОЛЬЗОВАТЕЛЯ: список хранит ПОРЯДОК
    /// показа (сверху вниз как в чате), поэтому сортировать его где-либо ещё нельзя.
    /// Пустой массив — валидное состояние «юзер ничего не выбрал».
    ///
    /// Второй, независимый сигнал — `visible` в frontmatter `.md` агента и в корне
    /// YAML-workflow: это решение АВТОРА «предлагать ли запись в каталоге». Он не
    /// подменяет этот список, а лишь убирает запись из правой колонки каталога
    /// (см. `utils/agent-visibility.ts`).
    #[serde(default = "default_agent_visibility")]
    pub agent_visibility: Vec<String>,
    #[serde(default)]
    pub models_dir: Option<String>,
    #[serde(default)]
    pub model_params: HashMap<String, ModelParams>,
    #[serde(default = "default_context_size")]
    pub context_size: u32,
    #[serde(default = "default_max_gen_tokens")]
    pub max_gen_tokens: u32,
    /// Бюджет думателя (reasoning) модели в токенах: 0 — думатель запрещён,
    /// N>0 — лимит размышлений до ответа (передаётся в llama-server
    /// --reasoning-budget). Размышления не попадают в content и в историю.
    #[serde(default = "default_reasoning_budget")]
    pub reasoning_budget: u32,
    /// Устарело (UI убран): всегда false. Старые ключи в app_config.json
    /// игнорируются при загрузке (см. load_config). BeeLlama включает KVarN
    /// через source.runtime в engine_sources.json.
    #[serde(default = "default_kv_quant_keys")]
    pub kv_quant_keys: bool,
    #[serde(default = "default_kv_quant_values")]
    pub kv_quant_values: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Устарело (UI убран): всегда "Auto". Старые значения ChatML/Gemma/…
    /// принудительно сбрасываются в load_config.
    #[serde(default = "default_prompt_format")]
    pub prompt_format: String,
    #[serde(default = "default_confidence_threshold")]
    pub confidence_threshold: f32,
    #[serde(default = "default_show_advanced_features")]
    pub show_advanced_features: bool,
    #[serde(default)]
    pub mmproj_files: HashMap<String, String>,
    #[serde(default)]
    pub model_meta: HashMap<String, ModelMeta>,
    #[serde(default)]
    pub llamacpp_dir: Option<String>,
    /// Источник бинарей движка: "ggml-org" (дефолт) / "beellama" (KVarN) /
    /// "prismml" (модели Bonsai). None = дефолт (ggml-org). См. engine_sources.json плагина.
    #[serde(default)]
    pub engine_source: Option<String>,
    /// Предпочтение юзера: какой бекенд движка использовать ("auto" / "cpu" /
    /// "cuda-12.4" / "cuda-13.3" / "vulkan" / "hip-radeon"). None = авто.
    #[serde(default)]
    pub engine_variant: Option<String>,
    #[serde(default = "default_allow_error_reports")]
    pub allow_error_reports: bool,
    /// Масштаб шрифта чата (1.0 = 100%, текущий размер по умолчанию).
    #[serde(default = "default_chat_font_scale")]
    pub chat_font_scale: f32,
    /// Путь к .gguf модели, выступающей в роли переводчика сообщений.
    #[serde(default)]
    pub translator_model: Option<String>,
    /// Целевой язык перевода: "ru" — русский, "en" — английский.
    #[serde(default = "default_translator_lang")]
    pub translator_lang: String,
    /// Рабочая директория для кодера (bash tool current_dir).
    #[serde(default)]
    pub workdir: Option<String>,
    /// Корень общего хранилища данных (`KingOrchData`): движки (llamacpp,
    /// 9router, sdcpp), бандлы и новые модели. None = вычисляется автоматом
    /// (диск с макс. свободным местом, см. infra::data_dir).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    /// Папка движка stable-diffusion.cpp (ключ плагина image-engine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdcpp_dir: Option<String>,
    /// Папка бандла весов ImageGEN (ключ плагина image-engine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_bundle_dir: Option<String>,
    /// Папка видео-бандлов ImageGEN (ключ плагина image-engine; MiniMax H3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_bundle_dir: Option<String>,
    /// Путь к soffice.exe (LibreOffice) для Excel-тулов: пересчёт формул и
    /// PDF-рендер. None = авто-детект (PATH → стандартные пути установки,
    /// см. excel_tools::soffice::detect_soffice). Пересчёт опционален:
    /// статические гейты формул работают и без него.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub libreoffice_path: Option<String>,
}

fn default_translator_lang() -> String {
    "ru".to_string()
}

fn default_context_size() -> u32 { 24576 }
fn default_max_gen_tokens() -> u32 { 2048 }
fn default_reasoning_budget() -> u32 { 1500 }
fn default_kv_quant_keys() -> bool { false }
fn default_kv_quant_values() -> bool { false }
fn default_theme() -> String { "dark".to_string() }
fn default_prompt_format() -> String { "Auto".to_string() }
fn default_confidence_threshold() -> f32 { 0.8 }
fn default_show_advanced_features() -> bool { false }
/// Новому пользователю показываем только базового агента: остальное он
/// добавляет сам в Настройках → «Агенты в чате».
fn default_agent_visibility() -> Vec<String> { vec!["basic".to_string()] }
fn default_allow_error_reports() -> bool { true }
fn default_chat_font_scale() -> f32 { 1.0 }

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab: None,
            models: Vec::new(),
            last_model: None,
            last_agent: None,
            agent_visibility: default_agent_visibility(),
            models_dir: None,
            model_params: HashMap::new(),
            context_size: default_context_size(),
            max_gen_tokens: default_max_gen_tokens(),
            reasoning_budget: default_reasoning_budget(),
            kv_quant_keys: default_kv_quant_keys(),
            kv_quant_values: default_kv_quant_values(),
            theme: default_theme(),
            prompt_format: default_prompt_format(),
            confidence_threshold: default_confidence_threshold(),
            show_advanced_features: default_show_advanced_features(),
            mmproj_files: HashMap::new(),
            model_meta: HashMap::new(),
            llamacpp_dir: None,
            engine_source: None,
            engine_variant: None,
            allow_error_reports: default_allow_error_reports(),
            chat_font_scale: default_chat_font_scale(),
            translator_model: None,
            translator_lang: default_translator_lang(),
            workdir: None,
            data_dir: None,
            sdcpp_dir: None,
            image_bundle_dir: None,
            video_bundle_dir: None,
            libreoffice_path: None,
        }
    }
}

pub fn get_config_path(_app: &AppHandle) -> PathBuf {
    let base = crate::infra::storage::app_data_root();
    // Корень уже пробирован настоящей пробой, поэтому недоступность здесь —
    // уже не молчание: причина написана в лог при выборе корня.
    if let Err(e) = fs::create_dir_all(&base) {
        log::error!(
            "get_config_path: каталог данных {} недоступен ({}). Конфиг не будет сохранён.",
            base.display(),
            e
        );
    }
    base.join("app_config.json")
}

/// Имя папки данных приложения. ДОЛЖНО совпадать с `identifier` из
/// tauri.conf.json (используется только для чтения конфига ДО создания
/// Tauri-приложения, когда AppHandle ещё недоступен). Движковые ключи сюда
/// не входят — ими владеет плагин llama-engine в собственном каталоге.
pub const APP_DATA_DIR_NAME: &str = "com.kingorch.app";

/// Папка данных приложения без AppHandle (APPDATA/<APP_DATA_DIR_NAME>).
pub fn app_data_dir_early() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(APP_DATA_DIR_NAME)
}

/// Читает конфиг ДО создания Tauri-приложения (main.rs: решение о телеметрии
/// принимается до регистрации плагина). Если файла нет — default (анонимные
/// отчёты включены).
///
/// Чтение идёт через `json-store`, а не `fs::read_to_string`: если запись
/// оборвалась на середине, значение лежит в журнале, и прямой `fs` его не видит
/// — пользователь получил бы настройки по умолчанию вместо своих.
pub fn load_config_early() -> AppConfig {
    let mut cfg = parse_config(json_store::read_text(&app_data_dir_early().join("app_config.json")));
    apply_engine_keys(&mut cfg, &engine_config::load_config_early());
    cfg
}

pub fn load_config(app: &AppHandle) -> AppConfig {
    let mut cfg = parse_config(json_store::read_text(&get_config_path(app)));
    apply_engine_keys(&mut cfg, &engine_config::load_config());
    cfg
}

/// Накатывает движковые ключи из конфига плагина поверх хостовых значений.
/// Копии движковых ключей в хостовом файле — остатки старой схемы (до переезда
/// плагина в собственный каталог) и выигрывать никогда не должны. Выбор модели
/// (`last_model`) не накатывается — он хостовый (инцидент 13.11.26).
fn apply_engine_keys(cfg: &mut AppConfig, eng: &EngineConfig) {
    cfg.models = eng.models.clone();
    cfg.models_dir = eng.models_dir.clone();
    cfg.model_params = eng.model_params.clone();
    cfg.mmproj_files = eng.mmproj_files.clone();
    cfg.model_meta = eng.model_meta.clone();
    cfg.llamacpp_dir = eng.llamacpp_dir.clone();
    cfg.engine_source = eng.engine_source.clone();
    cfg.engine_variant = eng.engine_variant.clone();
}

/// Разбор прочитанного текста конфига. Разбор не удался — дефолт, но причина
/// уходит в лог: «конфиг сломан» и «конфига нет» выглядели бы одинаково, и
/// пользователь решил бы, что настройки сохранены (core rules §2.2).
fn parse_config(read: Result<Option<String>, std::io::Error>) -> AppConfig {
    match read {
        Ok(Some(data)) => {
            match serde_json::from_str::<AppConfig>(&data) {
                Ok(mut cfg) => {
                    sanitize_retired_fields(&mut cfg);
                    sanitize_disabled_router_models(&mut cfg);
                    cfg
                }
                Err(e) => {
                    log::error!("load_config: конфиг не разобран ({}). Беру значения по умолчанию; файл оставлен как есть.", e);
                    AppConfig::default()
                }
            }
        }
        Ok(None) => AppConfig::default(),
        Err(e) => {
            log::error!("load_config: конфиг не прочитан ({}). Беру значения по умолчанию.", e);
            AppConfig::default()
        }
    }
}

/// Старые ключи UI, снятые с юзера: всегда дефолт (false / Auto).
/// Сбрасывается при каждом чтении — мигрирует app_config.json без ручной чистки.
fn sanitize_retired_fields(cfg: &mut AppConfig) {
    cfg.kv_quant_keys = false;
    cfg.kv_quant_values = false;
    cfg.prompt_format = "Auto".to_string();
}

/// Роутеры, выключенные 28.11.2026 (решение владельца: хватает Gateway как
/// основного и 9Router как запасного). Модель с таким префиксом больше не
/// распознаётся нигде — ни сохранённый выбор, ни чат-ход.
pub const DISABLED_ROUTER_PREFIXES: &[&str] = &["extremerouter:", "omniroute:"];

/// True, если путь модели принадлежит выключенному роутеру (SSOT проверки —
/// api/chat.rs гейтит чат-ход этой же функцией).
pub fn is_disabled_router_model(path: &str) -> bool {
    DISABLED_ROUTER_PREFIXES.iter().any(|p| path.starts_with(p))
}

/// Сохранённый выбор модели с префиксом выключенного роутера сбрасывается
/// при каждом чтении — миграция app_config.json без ручной чистки (прецедент
/// sanitize_retired_fields). Файл не переписывается: значение остаётся на
/// диске, но никогда не выигрывает.
fn sanitize_disabled_router_models(cfg: &mut AppConfig) {
    let Some(path) = cfg.last_model.as_deref() else { return };
    if is_disabled_router_model(path) {
        log::warn!("load_config: сохранённая модель «{path}» — роутер отключён 28.11.2026 (остались Gateway и 9Router). Выбор сброшен.");
        cfg.last_model = None;
    }
}

pub fn save_config(app: &AppHandle, config: &AppConfig) -> Result<(), String> {
    let path = get_config_path(app);
    save_config_file(&path, config)
}

pub fn save_config_file(path: &Path, config: &AppConfig) -> Result<(), String> {
    let host_value = serde_json::to_value(config).map_err(|e| e.to_string())?;
    json_store::update_json(path, move |root: &mut serde_json::Value| {
        if !root.is_object() {
            *root = serde_json::json!({});
        }
        if let (serde_json::Value::Object(root_map), serde_json::Value::Object(host_map)) =
            (root, host_value)
        {
            for (k, v) in host_map {
                root_map.insert(k, v);
            }
            // Движковые ключи владеются общим файлом плагина (см. модульный
            // док): копия в хостовом файле — вторая правда, из-за которой
            // чат и панель моделей расходились. Вырезаем даже если остались
            // с прошлых версий.
            for k in ENGINE_KEYS {
                root_map.remove(*k);
            }
        }
    })
}

/// Записывает движковые пути (`llamacpp_dir`, `models_dir`) в общий конфиг
/// движка (смена хранилища `KingOrchData` пересчитывает производные папки).
pub fn set_engine_dirs(
    // app больше не нужен: конфиг движка теперь читает/пишет ядро
    // llama-engine-core через json_store (сигнатура двери сохранена).
    _app: &AppHandle,
    llamacpp_dir: Option<String>,
    models_dir: Option<String>,
) -> Result<(), String> {
    let mut eng = engine_config::load_config();
    eng.llamacpp_dir = llamacpp_dir;
    eng.models_dir = models_dir;
    engine_config::save_config(&eng)
}

// ─────────────────────────────────────────────────────────────────────────────
// Бандлимые ресурсы: единый резолвер (26.11.2026)
//
// До этой правки каждый ресурс (`agents/`, `mcp_servers/`, `tasks_for_test_llm/`,
// `sampling_presets.json`) искался своим каскадом кандидатов, и в установленной
// копии последним кандидатом всегда был корень `$INSTDIR`. Причина инцидента:
// NSIS `/UPDATE` не удаляет файлы, которых нет в текущей сборке (`$UpdateMode = 1`
// → `Goto reinst_done` минует старый uninstall.exe, а секция Uninstall статична
// для своей сборки), поэтому призраки прошлых версий живут в корне вечно и
// участвуют в резолве. Инцидент: старый `agents/psychotherapist/archive/
// shadow_worker.md` побеждал актуальный `frontend/shadow_worker.md`.
//
// Теперь у ресурсов ОДНА раскладка и ОДИН резолвер:
//   * dev-репозиторий  → файлы прямо из исходников;
//   * установленная копия → строго `resources/<version>/` (никакого корня $INSTDIR).
// Отсутствие `resources/<version>` — громкая ошибка в лог, а не тихий откат на
// корень (откат и был механизмом подхвата мусора).
// ─────────────────────────────────────────────────────────────────────────────

/// Режим запуска: dev-репозиторий или установленная копия.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeLayout {
    /// Запуск из дерева исходников: ресурсы читаются напрямую из репозитория.
    DevRepo { repo_root: PathBuf },
    /// Установленная копия: ресурсы строго из `resources/<version>/`.
    Installed { exe_dir: PathBuf },
}

/// Бандлимый ресурс приложения (всё, что кладёт установщик).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundledResource {
    Agents,
    McpServers,
    TasksForTestLlm,
    SamplingPresets,
    CloudRoutersGateway,
}

/// Папка exe через реестр раскладки путей (Фаза A2): единственный легальный
/// current_exe — внутри реестра (портативная раскладка = прежнее поведение).
fn exe_dir_early() -> PathBuf {
    crate::infra::paths::exe_dir()
}

/// Корень репозитория: `src-tauri/Cargo.toml` + `agents/` существуют вместе.
fn is_repo_root(dir: &Path) -> bool {
    dir.join("src-tauri").join("Cargo.toml").is_file() && dir.join("agents").is_dir()
}

/// Кандидаты корня репозитория для dev-запуска.
///
/// 1. `target/<profile>/../../..` — классическая раскладка (target внутри проекта).
/// 2. `CARGO_MANIFEST_DIR` (путь крейта на машине сборки) — нужен на машинах с
///    ОБЩИМ `target-dir` (`~/.cargo/config.toml → build.target-dir`): exe лежит в
///    `D:/Programs/cargo-target/release`, и подъём на 3 уровня вверх даёт
///    `D:/Programs`, а не репозиторий. Dev и установленная копия на такой машине
///    сосуществуют, поэтому этот кандидат используется ТОЛЬКО когда маркеров
///    установки рядом с exe нет (см. [`runtime_layout`]).
fn repo_root_candidate(exe_dir: &Path) -> Option<PathBuf> {
    let up3 = exe_dir.join("..").join("..").join("..");
    if is_repo_root(&up3) {
        return Some(up3);
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir.parent() {
        if is_repo_root(root) {
            return Some(root.to_path_buf());
        }
    }
    None
}

/// Маркер установленной копии рядом с exe.
///
/// Только `uninstall.exe`: его пишет NSIS-установщик. Папка `resources/`
/// маркером НЕ является — её создаёт и `generate_installer.bat` в build-output
/// (`D:\Programs\cargo-target\release\resources\<version>`). Пока маркером
/// считалась любая `resources/`, dev-exe после сборки установщика переставал
/// видеть репозиторий и читал старый staged-снимок агентов (инцидент
/// 03.12.2026: правки агентов не доходили до запущенного приложения).
/// Портативная копия без `uninstall.exe` не теряет раскладку: если репозитория
/// рядом нет, [`runtime_layout`] всё равно возвращает `Installed`.
fn has_install_markers(exe_dir: &Path) -> bool {
    exe_dir.join("uninstall.exe").is_file()
}

/// Режим запуска. Определяется по фактам на диске, без догадок.
pub fn runtime_layout() -> RuntimeLayout {
    let exe_dir = exe_dir_early();
    if !has_install_markers(&exe_dir) {
        if let Some(repo_root) = repo_root_candidate(&exe_dir) {
            return RuntimeLayout::DevRepo { repo_root };
        }
    }
    RuntimeLayout::Installed { exe_dir }
}

/// Каталог ресурсов текущей версии в установленной копии.
pub fn installed_version_dir(exe_dir: &Path) -> PathBuf {
    exe_dir
        .join("resources")
        .join(env!("CARGO_PKG_VERSION"))
}

/// Абсолютный путь бандлимого ресурса (SSOT для всего приложения).
///
/// В `Installed`-режиме — строго `resources/<version>/…`; фоллбэка на корень
/// `$INSTDIR` нет by design. Отсутствующий каталог версии означает сломанную
/// (или чужую) установку: пишем `log::error!` с ожидаемым путём. Возвращаем тот
/// же путь версии, а не корень — пустой каталог даст честный «агентов нет»
/// вместо тихого подхвата призраков.
pub fn bundled_resource(resource: BundledResource) -> PathBuf {
    // M2 (PRP Android-gateway): единый резолвер путей. На Android реестр
    // отдаёт каталог материализованных из APK ресурсов; раньше здесь строится
    // Desktop-раскладка `resources/<version>` и агенты не находились вовсе
    // (CARGO_MANIFEST_DIR = путь ПК). Desktop сохраняет прежний контракт.
    if let Some(base) = crate::infra::paths::bundled_data_dir() {
        let path = resolve_bundled_mobile(&base, resource);
        if !path.exists() {
            log::error!(
                "[resources] bundled-ресурс не материализован: {} — проверьте распаковку assets при старте",
                path.display()
            );
        }
        return path;
    }
    resolve_bundled_resource(runtime_layout(), resource)
}

/// Ядро мобильной раскладки: ресурсы лежат в материализованной из APK папке,
/// НЕ в `resources/<version>` рядом с exe (того на Android физически нет).
pub(crate) fn resolve_bundled_mobile(base: &Path, resource: BundledResource) -> PathBuf {
    match resource {
        BundledResource::Agents => base.join("agents"),
        BundledResource::McpServers => base.join("mcp_servers"),
        BundledResource::TasksForTestLlm => base.join("tasks_for_test_llm"),
        BundledResource::SamplingPresets => base.join("sampling_presets.json"),
        BundledResource::CloudRoutersGateway => {
            log::error!(
                "[resources] cloud-routers-gateway.exe недоступен в мобильной раскладке; \
                 шлюз работает in-process"
            );
            base.join("cloud-routers-gateway.exe")
        }
    }
}

/// Ядро [`bundled_resource`], отделённое от `current_exe()`.
///
/// Нужно для тестов: `runtime_layout()` в тестовом бинаре всегда даёт `DevRepo`
/// (exe лежит в `target/<profile>/`), поэтому раскладку `Installed` иначе не
/// проверить. Раскладка — контракт Фазы A, её обязан стеречь тест, а не память.
pub(crate) fn resolve_bundled_resource(layout: RuntimeLayout, resource: BundledResource) -> PathBuf {
    match layout {
        RuntimeLayout::DevRepo { repo_root } => match resource {
            BundledResource::Agents => repo_root.join("agents"),
            BundledResource::McpServers => repo_root.join("src-tauri").join("mcp_servers"),
            BundledResource::TasksForTestLlm => repo_root.join("tasks_for_test_llm"),
            BundledResource::SamplingPresets => repo_root.join("sampling_presets.json"),
            BundledResource::CloudRoutersGateway => {
                repo_root.join("src-tauri").join("resources").join("cloud-routers-gateway.exe")
            }
        },
        RuntimeLayout::Installed { exe_dir } => {
            let version_dir = installed_version_dir(&exe_dir);
            if !version_dir.is_dir() {
                log::error!(
                    "[resources] каталог ресурсов версии не найден: {} — установка повреждена или \
                     версия exe не совпадает с версией установщика. Ресурсы в корне папки установки \
                     НЕ читаются (это источник агентов-призраков). Переустановите приложение.",
                    version_dir.display()
                );
            }
            match resource {
                BundledResource::Agents => version_dir.join("agents"),
                BundledResource::McpServers => version_dir.join("mcp_servers"),
                BundledResource::TasksForTestLlm => version_dir.join("tasks_for_test_llm"),
                BundledResource::SamplingPresets => version_dir.join("sampling_presets.json"),
                BundledResource::CloudRoutersGateway => {
                    // Остаётся в корне: плагин cloud-routers ищет бинарь рядом с
                    // exe хоста (кросс-апп контракт, менять его ради раскладки
                    // незачем — файл не сканируется как каталог и призраком быть
                    // не может, `/UPDATE` его перезаписывает).
                    exe_dir.join("cloud-routers-gateway.exe")
                }
            }
        }
    }
}

/// Удаление ресурсов прошлых версий и legacy-хвостов из корня установки.
///
/// Работает ТОЛЬКО в установленной копии и только при подтверждённой раскладке
/// версии. Каждый guard — измеряемый факт на диске, не «наверное, это релиз».
///
/// Что делает:
/// 1. `resources/<любая версия ≠ текущей>` → удалить (откат сам восстановит:
///    старый установщик положит свою папку, старый exe прочитает её).
/// 2. Одноразовая миграция с версий ≤ 26.11.11: удалить legacy-ресурсы из КОРНЯ
///    `$INSTDIR` по явному белому списку (`agents/`, `mcp_servers/`,
///    `tasks_for_test_llm/`, `sampling_presets.json`) — именно там жили призраки.
///
/// Что НЕ трогает: `redist/`, `resources/`, exe, `uninstall.exe`,
/// `cloud-routers-gateway.exe`, `*_outputs/`, `session_logs/`, `*.log`,
/// `crash_dump*`, `KingOrchData/`, `llamacpp/`, движковые папки.
pub fn cleanup_stale_bundled_resources() {
    let exe_dir = match runtime_layout() {
        RuntimeLayout::Installed { exe_dir } => exe_dir,
        RuntimeLayout::DevRepo { .. } => return,
    };
    cleanup_stale_in_dir(&exe_dir, env!("CARGO_PKG_VERSION"));
}

/// Тело очистки, отделённое от окружения: принимает каталог установки и версию
/// явно. Так поведение доказывается тестом на временной папке, а не зависит от
/// того, откуда запущен тестовый бинарь (он лежит в `target/<profile>/`, где
/// `runtime_layout()` даёт DevRepo).
fn cleanup_stale_in_dir(exe_dir: &Path, current_version: &str) {
    // Guard: папка не должна быть деревом исходников (запуск релизной сборки из
    // репозитория — легитимный сценарий, чистить там нечего и опасно).
    if exe_dir.join("Cargo.toml").exists() || exe_dir.join(".git").exists() {
        return;
    }

    let version_dir = exe_dir.join("resources").join(current_version);
    if !version_dir.is_dir() {
        // Ресурсы текущей версии не распакованы — удалять старые НЕЛЬЗЯ: останемся
        // без ресурсов вообще.
        return;
    }

    let resources_root = exe_dir.join("resources");
    if let Ok(entries) = fs::read_dir(&resources_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == current_version {
                continue;
            }
            match fs::remove_dir_all(&path) {
                Ok(()) => log::info!("[resources] удалена папка прошлой версии: {}", path.display()),
                Err(e) => log::warn!(
                    "[resources] не удалось удалить {}: {} (повторим на следующем запуске)",
                    path.display(),
                    e
                ),
            }
        }
    }

    // Legacy-миграция: только для настоящей NSIS-установки (uninstall.exe).
    if !exe_dir.join("uninstall.exe").is_file() {
        return;
    }
    let legacy_dirs = ["agents", "mcp_servers", "tasks_for_test_llm"];
    let legacy_files = ["sampling_presets.json"];
    for dir in legacy_dirs {
        let path = exe_dir.join(dir);
        if path.is_dir() {
            match fs::remove_dir_all(&path) {
                Ok(()) => log::info!(
                    "[resources] legacy-каталог из корня установки удалён: {}",
                    path.display()
                ),
                Err(e) => log::warn!(
                    "[resources] не удалось удалить legacy-каталог {}: {}",
                    path.display(),
                    e
                ),
            }
        }
    }
    for file in legacy_files {
        let path = exe_dir.join(file);
        if path.is_file() {
            match fs::remove_file(&path) {
                Ok(()) => log::info!(
                    "[resources] legacy-файл из корня установки удалён: {}",
                    path.display()
                ),
                Err(e) => log::warn!(
                    "[resources] не удалось удалить legacy-файл {}: {}",
                    path.display(),
                    e
                ),
            }
        }
    }
}

pub fn find_agents_dir(_app: &AppHandle) -> PathBuf {
    bundled_resource(BundledResource::Agents)
}

/// agents-каталог БЕЗ AppHandle — для domain-слоя (инъекция `[ВЕТКА БАЗЫ]`,
/// 01.11.26). Тот же SSOT-резолвер, что и у [`find_agents_dir`].
pub fn find_agents_dir_early() -> std::path::PathBuf {
    bundled_resource(BundledResource::Agents)
}

pub fn find_mcp_servers_dir(_app: &AppHandle) -> PathBuf {
    bundled_resource(BundledResource::McpServers)
}

/// Директория с наборами задач для coding-бенчмарка LLM (tasks_for_test_llm/).
pub fn find_coding_tests_dir(_app: &AppHandle) -> PathBuf {
    bundled_resource(BundledResource::TasksForTestLlm)
}

/// Именованные пресеты параметров сэмплинга (sampling_presets.json)
pub type SamplingPresets = HashMap<String, ModelParams>;

/// Загружает пресеты из `sampling_presets.json` через SSOT-резолвер.
/// Отсутствие файла — не ошибка (поведение сохранено), но пишется в лог.
pub fn load_sampling_presets(project_dir: &Path) -> SamplingPresets {
    let mut candidates = vec![bundled_resource(BundledResource::SamplingPresets)];
    // Тестовые/доменные вызовы передают свой корень проекта явно (pipeline_test,
    // стенды). В установленной копии этот кандидат не нужен и не должен
    // подхватывать что-либо из корня установки — добавляем только в dev.
    if matches!(runtime_layout(), RuntimeLayout::DevRepo { .. }) {
        candidates.push(project_dir.join("sampling_presets.json"));
    }

    for path in &candidates {
        if let Ok(data) = fs::read_to_string(path) {
            if let Ok(presets) = serde_json::from_str::<SamplingPresets>(&data) {
                log::info!("[config] sampling_presets.json загружен из {}", path.display());
                return presets;
            }
        }
    }
    log::warn!(
        "[config] sampling_presets.json не найден (проверено: {:?}), пресеты не загружены",
        candidates.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()
    );
    HashMap::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Очистка прошлых версий и legacy-хвостов: удаляется ТОЛЬКО чужое.
    ///
    /// Инцидент 26.11.26: NSIS `/UPDATE` не удаляет файлы, которых нет в текущей
    /// сборке, поэтому призраки (`agents/psychotherapist/archive/shadow_worker.md`)
    /// жили в корне установки вечно и побеждали в резолве. Тест фиксирует границу:
    /// старые `resources/<ver>/` и legacy-корень уходят, ресурсы текущей версии и
    /// пользовательские данные остаются.
    #[test]
    fn cleanup_stale_resources_removes_only_old_versions_and_legacy() {
        let root = std::env::temp_dir().join(format!(
            "king_orch_cleanup_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let touch = |rel: &str, body: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
        };

        // Текущая версия — есть.
        touch("resources/26.11.12/agents/frontend/shadow_worker.md", "new");
        // Прошлая версия — должна исчезнуть целиком.
        touch("resources/26.11.11/agents/archive/shadow_worker.md", "ghost");
        // Legacy-корень (миграция с версий ≤ 26.11.11) — должен исчезнуть.
        touch("agents/psychotherapist/archive/shadow_worker.md", "ghost");
        touch("mcp_servers/time.ts", "x");
        touch("tasks_for_test_llm/t1.json", "x");
        touch("sampling_presets.json", "{}");
        // Пользовательские данные и прочее — НЕ трогать.
        touch("redist/vcruntime140.dll", "dll");
        touch("image_outputs/1/a.png", "png");
        touch("video_outputs/last_video_req.json", "{}");
        touch("session_logs/1.log", "log");
        touch("king_orch.log", "log");
        touch("uninstall.exe", "stub");
        touch("king_orch.exe", "stub");
        touch("cloud-routers-gateway.exe", "stub");

        cleanup_stale_in_dir(&root, "26.11.12");

        let exists = |rel: &str| root.join(rel).exists();
        assert!(!exists("resources/26.11.11"), "папка прошлой версии не удалена");
        assert!(exists("resources/26.11.12/agents/frontend/shadow_worker.md"), "ресурсы текущей версии удалены");
        assert!(!exists("agents"), "legacy-каталог agents/ из корня не удалён");
        assert!(!exists("mcp_servers"), "legacy-каталог mcp_servers/ не удалён");
        assert!(!exists("tasks_for_test_llm"), "legacy-каталог tasks_for_test_llm/ не удалён");
        assert!(!exists("sampling_presets.json"), "legacy sampling_presets.json не удалён");
        for keep in [
            "redist/vcruntime140.dll",
            "image_outputs/1/a.png",
            "video_outputs/last_video_req.json",
            "session_logs/1.log",
            "king_orch.log",
            "uninstall.exe",
            "king_orch.exe",
            "cloud-routers-gateway.exe",
        ] {
            assert!(exists(keep), "удалено то, что трогать нельзя: {}", keep);
        }

        let _ = fs::remove_dir_all(&root);
    }

    /// Cleanup обязан отказаться работать в дереве исходников: там `agents/` —
    /// это репозиторий, а не legacy-хвост установки.
    #[test]
    fn cleanup_refuses_to_run_in_dev_repo() {
        let root = std::env::temp_dir().join(format!(
            "king_orch_cleanup_dev_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let agents = root.join("agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join("basic.md"), "agent").unwrap();
        fs::write(root.join("Cargo.toml"), "[package]").unwrap();
        // Даже при наличии resources/<версии> (иначе guard сработал бы по другой
        // причине) дерево исходников не чистится.
        let cur = root.join("resources").join(env!("CARGO_PKG_VERSION"));
        fs::create_dir_all(&cur).unwrap();
        let old = root.join("resources").join("1.0.0");
        fs::create_dir_all(&old).unwrap();

        cleanup_stale_in_dir(&root, env!("CARGO_PKG_VERSION"));

        assert!(agents.join("basic.md").exists(), "в dev-репозитории удалены агенты");
        assert!(old.exists(), "в dev-репозитории удалена папка чужой версии");

        let _ = fs::remove_dir_all(&root);
    }

    /// Без распакованных ресурсов текущей версии cleanup не удаляет НИЧЕГО:
    /// иначе сломанная установка осталась бы вообще без ресурсов.
    #[test]
    fn cleanup_refuses_when_current_version_missing() {
        let root = std::env::temp_dir().join(format!(
            "king_orch_cleanup_nocur_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let old = root.join("resources").join("26.11.11");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("a.md"), "x").unwrap();
        let agents = root.join("agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join("basic.md"), "agent").unwrap();
        fs::write(root.join("uninstall.exe"), "stub").unwrap();

        cleanup_stale_in_dir(&root, "26.11.12");

        assert!(old.exists(), "удалена прошлая версия, хотя ресурсы текущей не распакованы");
        assert!(agents.join("basic.md").exists(), "удалён legacy-каталог при отсутствии ресурсов версии");

        let _ = fs::remove_dir_all(&root);
    }

    /// Раскладка ресурсов — контракт Фазы A: в установленной копии ВСЁ, что
    /// сканируется как каталог, живёт строго в `resources/<version>/`; в корне
    /// остаётся только бинарь шлюза (кросс-апп контракт плагина cloud-routers).
    ///
    /// Страж ловит регресс «фоллбэк на корень $INSTDIR»: именно он воскрешал
    /// призрака `agents/psychotherapist/archive/shadow_worker_old_version.md`.
    #[test]
    fn installed_layout_never_resolves_scanned_resources_from_install_root() {
        let exe_dir = PathBuf::from("D:\\Programs\\nildencorp\\King Orch");
        let layout = RuntimeLayout::Installed { exe_dir: exe_dir.clone() };
        let version_dir = exe_dir.join("resources").join(env!("CARGO_PKG_VERSION"));

        for (resource, tail) in [
            (BundledResource::Agents, "agents"),
            (BundledResource::McpServers, "mcp_servers"),
            (BundledResource::TasksForTestLlm, "tasks_for_test_llm"),
            (BundledResource::SamplingPresets, "sampling_presets.json"),
        ] {
            let resolved = resolve_bundled_resource(layout.clone(), resource);
            assert_eq!(
                resolved,
                version_dir.join(tail),
                "{:?} обязан читаться из папки версии, а не из корня установки",
                resource
            );
            assert_ne!(
                resolved,
                exe_dir.join(tail),
                "{:?} разрешён в корень установки — это и есть путь призрака",
                resource
            );
        }

        // Бинарь шлюза — исключение по контракту плагина: лежит рядом с exe хоста.
        assert_eq!(
            resolve_bundled_resource(layout, BundledResource::CloudRoutersGateway),
            exe_dir.join("cloud-routers-gateway.exe"),
            "шлюз обязан оставаться рядом с exe хоста (контракт plugin-cloud-routers)"
        );
    }

    /// M2: мобильная раскладка не должна строить `resources/<version>` рядом с
    /// exe — на Android этого каталога нет, отсюда и был пустой список агентов.
    #[test]
    fn mobile_layout_never_uses_install_resources_dir() {
        let base = PathBuf::from("/data/user/0/com.kingorch.app/files/bundled/26.11.17");
        let agents = resolve_bundled_mobile(&base, BundledResource::Agents);
        assert_eq!(agents, base.join("agents"));
        assert_ne!(agents, base.join("resources").join(env!("CARGO_PKG_VERSION")).join("agents"));
        assert_eq!(
            resolve_bundled_mobile(&base, BundledResource::SamplingPresets),
            base.join("sampling_presets.json")
        );
        assert_eq!(
            resolve_bundled_mobile(&base, BundledResource::CloudRoutersGateway),
            base.join("cloud-routers-gateway.exe")
        );
    }

    /// Build-output с staged `resources/<version>/` — НЕ установленная копия.
    /// Маркер установки только `uninstall.exe` (NSIS); иначе dev-exe после
    /// `generate_installer.bat` читал старый снимок агентов вместо репозитория.
    #[test]
    fn staged_resources_without_uninstaller_are_not_an_install() {
        let root = std::env::temp_dir().join(format!(
            "king_orch_layout_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("resources").join("26.11.19").join("agents"))
            .unwrap();

        assert!(
            !has_install_markers(&root),
            "staged resources/ в build-output не должны включать Installed-режим"
        );

        fs::write(root.join("uninstall.exe"), "stub").unwrap();
        assert!(
            has_install_markers(&root),
            "uninstall.exe — единственный маркер установленной копии"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// Dev-раскладка не знает про `resources/<version>/` вообще: ресурсы читаются
    /// из дерева исходников. Иначе dev-сборка после `generate_installer.bat`
    /// подхватила бы staged-копию вместо живых агентов.
    #[test]
    fn dev_layout_resolves_resources_from_repo_root() {
        let repo_root = PathBuf::from("D:\\Projects\\king_orch_3");
        let layout = RuntimeLayout::DevRepo { repo_root: repo_root.clone() };

        assert_eq!(
            resolve_bundled_resource(layout.clone(), BundledResource::Agents),
            repo_root.join("agents")
        );
        assert_eq!(
            resolve_bundled_resource(layout.clone(), BundledResource::McpServers),
            repo_root.join("src-tauri").join("mcp_servers")
        );
        assert_eq!(
            resolve_bundled_resource(layout, BundledResource::SamplingPresets),
            repo_root.join("sampling_presets.json")
        );
    }

    #[test]
    fn test_tab_state_accepts_camel_and_snake_case() {
        let camel: TabState = serde_json::from_str(
            r#"{"id":"t1","type":"chat","sessionId":"s1"}"#,
        )
        .unwrap();
        assert_eq!(camel.session_id.as_deref(), Some("s1"));

        let snake: TabState = serde_json::from_str(
            r#"{"id":"t1","type":"chat","session_id":"s1"}"#,
        )
        .unwrap();
        assert_eq!(snake, camel);
    }

    /// Старые app_config.json могли хранить `customTitle` — собственный ярлык
    /// вкладки, который затенял `title` сессии. Поле удалено из схемы, и serde
    /// обязана молча его игнорировать, а не ронять загрузку всего конфига.
    #[test]
    fn test_tab_state_ignores_retired_custom_title() {
        let legacy: TabState = serde_json::from_str(
            r#"{"id":"t1","type":"chat","sessionId":"s1","customTitle":"Мой ярлык"}"#,
        )
        .unwrap();
        assert_eq!(legacy.session_id.as_deref(), Some("s1"));
        assert_eq!(legacy.title.as_deref(), None);
        assert_eq!(serde_json::to_value(&legacy).unwrap().get("customTitle"), None);
    }

    /// Старые app_config.json хранили `two_phase_default` — двухфазный режим
    /// генерации удалён из приложения (см. tasks/17.10.26). serde обязана
    /// молча игнорировать неизвестный ключ, а не ронять загрузку конфига.
    #[test]
    fn test_app_config_ignores_retired_two_phase_default() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"models": [], "last_model": null, "two_phase_default": false, "theme": "dark"}"#,
        )
        .unwrap();
        assert_eq!(cfg.theme, "dark");
        assert_eq!(
            serde_json::to_value(&cfg).unwrap().get("two_phase_default"),
            None
        );
    }

    #[test]
    fn test_save_config_file_preserves_external_fields() {
        let tmp = std::env::temp_dir().join(format!("king_orch_cfg_test_{}.json", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let initial_json = r#"{"cloud_routers":{"9router":{"dir":"D:\\custom\\9router","port":20128}}}"#;
        fs::write(&tmp, initial_json).unwrap();

        let cfg = AppConfig::default();
        save_config_file(&tmp, &cfg).unwrap();

        let saved = fs::read_to_string(&tmp).unwrap();
        let val: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let _ = fs::remove_file(&tmp);

        assert_eq!(
            val.get("cloud_routers")
                .and_then(|cr| cr.get("9router"))
                .and_then(|nr| nr.get("dir"))
                .and_then(|d| d.as_str()),
            Some("D:\\custom\\9router")
        );
    }

    /// Движковые ключи владеются общим файлом плагина: сохранение хостового
    /// конфига обязано вырезать их (в том числе остатки старой схемы, уже
    /// лежащие в файле), иначе в хостовом файле снова появится вторая копия
    /// правды, расходящаяся с панелью моделей (инцидент 25.10.26).
    #[test]
    fn test_save_config_file_strips_engine_keys() {
        let tmp = std::env::temp_dir().join(format!("king_orch_cfg_strip_{}.json", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        // Остатки старой схемы: движковые ключи в хостовом файле.
        let initial_json = r#"{"models":["D:\\old\\stale.gguf"],"last_model":"D:\\old\\stale.gguf","theme":"dark"}"#;
        fs::write(&tmp, initial_json).unwrap();

        let mut cfg = AppConfig::default();
        cfg.theme = "light".to_string();
        cfg.models = vec!["D:\\new\\model.gguf".to_string()];
        save_config_file(&tmp, &cfg).unwrap();

        let saved = fs::read_to_string(&tmp).unwrap();
        let val: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let _ = fs::remove_file(&tmp);

        for key in ENGINE_KEYS {
            assert!(
                val.get(*key).is_none(),
                "движковый ключ «{key}» не должен попадать в хостовый файл, а он есть: {}",
                val.get(*key).unwrap()
            );
        }
        assert_eq!(val.get("theme").and_then(|t| t.as_str()), Some("light"));
    }

    /// Оверлей движковых ключей: файл плагина — SSOT, хостовые (устаревшие)
    /// значения проигрывают по всем восьми движковым ключам. Исключение —
    /// `last_model`: выбор модели это собственность ХОСТА (инцидент 13.11.26),
    /// оверлей его не трогает, хостовое значение выживает.
    #[test]
    fn test_apply_engine_keys_overrides_host_values() {
        let mut cfg = AppConfig::default();
        cfg.models = vec!["D:\\host\\stale.gguf".to_string()];
        cfg.last_model = Some("D:\\host\\mine.gguf".to_string());
        cfg.engine_variant = Some("cpu".to_string());

        let params = ModelParams::default();
        let mut eng = EngineConfig::default();
        eng.models = vec!["D:\\plugin\\fresh.gguf".to_string()];
        eng.models_dir = Some("D:\\KingOrchData\\models".to_string());
        eng.model_params.insert("D:\\plugin\\fresh.gguf".to_string(), params);
        eng.mmproj_files.insert(
            "D:\\plugin\\fresh.gguf".to_string(),
            "D:\\plugin\\fresh.mmproj.gguf".to_string(),
        );
        eng.model_meta.insert(
            "D:\\plugin\\fresh.gguf".to_string(),
            ModelMeta { uncen: true, vision: true, audio: false },
        );
        eng.llamacpp_dir = Some("D:\\KingOrchData\\llamacpp".to_string());
        eng.engine_source = Some("ggml-org".to_string());
        eng.engine_variant = Some("cuda-13.3".to_string());

        apply_engine_keys(&mut cfg, &eng);

        assert_eq!(cfg.models, eng.models);
        // last_model — хостовый: оверлей из общего файла плагина его НЕ затирает.
        assert_eq!(cfg.last_model.as_deref(), Some("D:\\host\\mine.gguf"));
        assert_eq!(cfg.models_dir, eng.models_dir);
        assert_eq!(cfg.model_params.len(), 1);
        assert!(cfg.model_params.contains_key("D:\\plugin\\fresh.gguf"));
        assert_eq!(
            cfg.mmproj_files.get("D:\\plugin\\fresh.gguf").map(String::as_str),
            Some("D:\\plugin\\fresh.mmproj.gguf")
        );
        assert_eq!(
            serde_json::to_value(cfg.model_meta.get("D:\\plugin\\fresh.gguf")).unwrap(),
            serde_json::to_value(ModelMeta { uncen: true, vision: true, audio: false }).unwrap()
        );
        assert_eq!(cfg.llamacpp_dir, eng.llamacpp_dir);
        assert_eq!(cfg.engine_source, eng.engine_source);
        assert_eq!(cfg.engine_variant.as_deref(), Some("cuda-13.3"));
    }

    /// Регрессия конфиг-ресета (26.10.26): `save_config_file` вырезает engine-ключи
    /// (`models`, `models_dir`, …) из хостового файла — это задумано (они живут в
    /// SSOT-файле плагина). Десериализатор `AppConfig` обязан пережить их отсутствие:
    /// иначе `serde_json::from_str` падает с `missing field models`, `parse_config`
    /// возвращает `AppConfig::default()` и теряются вкладки + `agent_visibility`.
    /// См. tasks/config-reset-after-engine-keys-strip.md.
    #[test]
    fn test_save_config_file_output_reparses_without_engine_keys() {
        let tmp = std::env::temp_dir().join(format!(
            "king_orch_rt_reparse_{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg: AppConfig = serde_json::from_str(
            r#"{"tabs":[{"id":"keep_main","type":"main","title":"Главная"}],
                "agent_visibility":["basic","soma_translator"]}"#,
        )
        .unwrap();
        save_config_file(&tmp, &cfg).unwrap();

        let saved = fs::read_to_string(&tmp).unwrap();
        let reloaded: AppConfig = serde_json::from_str(&saved)
            .expect("host-файл без engine-ключей должен парситься в AppConfig");
        let _ = fs::remove_file(&tmp);

        assert_eq!(reloaded.tabs.len(), 1, "табка должна выжить save→read round-trip");
        assert_eq!(reloaded.tabs[0].id.as_str(), "keep_main");
        assert_eq!(reloaded.agent_visibility.len(), 2);
        assert_eq!(reloaded.agent_visibility[0].as_str(), "basic");
        assert_eq!(reloaded.agent_visibility[1].as_str(), "soma_translator");
    }
}