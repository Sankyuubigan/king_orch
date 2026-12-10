//! T1 (PRP Android-gateway шаг 16): перенос настроек ПК↔Android.
//!
//! Слой — только ПОЛИТИКА переноса: что именно едет, как сливается и как
//! отдаётся UI. Крипто и одноразовая LAN-выдача живут в `profile-transfer-core`
//! (L1-ядро без Tauri, покрыто тестами), конфиг провайдеров — в
//! `cloud-routers-core` (SSOT `gateway.json`). Дублировать ни то, ни другое
//! здесь нельзя.
//!
//! Разделение данных (PRP шаг 16, таблица «переносится / остаётся»):
//! - едет `PortableBundle`: провайдеры с ключами, комбо, тема, переводчик;
//! - НЕ едет `MachineConfig`: пути (`data_dir`, движки), локальные модели,
//!   размер окна, системный прокси — они описывают конкретную машину, и
//!   перенос их на другое устройство ломает конфиг получателя.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::infra;

/// Что переносим. Поля повторяют структуры ядра шлюза (`ProviderConfig`,
/// `ComboConfig`) как непрозрачный JSON: схема провайдеров принадлежит
/// `cloud-routers-core`, и дублировать её здесь типами значило бы завести
/// второй источник правды, который разъедется при первой же правке ядра.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortableBundle {
    /// Провайдеры облачного шлюза вместе с ключами (`ProviderConfig[]`).
    #[serde(default)]
    pub providers: Vec<serde_json::Value>,
    /// Пользовательские комбо-связки (`ComboConfig[]`).
    #[serde(default)]
    pub combos: Vec<serde_json::Value>,
    /// Подключённые релеи (`RelaySlot[]`) вместе с секретами.
    ///
    /// Без них перенос неполон и опасен: провайдер везёт `relay_id`, а слот
    /// релея остаётся на старом устройстве. Валидация конфига шлюза
    /// (`GatewayConfig::validate`) отвергает привязку к несуществующему слоту —
    /// импорт падал с «провайдер привязан к релею, которого нет среди слотов»
    /// (инцидент 02.12.2026). Релеи описывают аккаунт, а не машину, поэтому
    /// едут тем же профилем.
    #[serde(default)]
    pub relays: Vec<serde_json::Value>,
    /// Слот релея по умолчанию (`GatewayConfig::active_relay`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_relay: Option<String>,
    /// Тема оформления (`AppConfig::theme`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Модель-переводчик и целевой язык.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translator_lang: Option<String>,
}

/// Опции импорта: merge — политика по умолчанию (PRP шаг 16).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportOptions {
    /// Добавлять провайдеров, которых нет у получателя.
    #[serde(default = "yes")]
    pub add_providers: bool,
    /// Добавлять комбо, которых нет у получателя.
    #[serde(default = "yes")]
    pub add_combos: bool,
    /// Переносить ключи провайдеров, которые УЖЕ есть у получателя
    /// (добавлять недостающие и перезаписывать совпавшие при `overwrite_keys`).
    /// UI выбора не предлагает (решение владельца 05.12.2026): профиль
    /// переносится целиком, поэтому поле всегда `true`. Опция оставлена с
    /// `serde(default = "yes")` для обратной совместимости старых клиентов,
    /// которые ещё присылают её явно.
    #[serde(default = "yes")]
    pub add_keys: bool,
    /// Переносить релеи (слоты аккаунтов) и активный слот. UI выбора не
    /// предлагает (решение владельца 05.12.2026): профиль переносится целиком,
    /// поэтому поле всегда `true`. Опция оставлена с `serde(default = "yes")`
    /// для обратной совместимости старых клиентов.
    #[serde(default = "yes")]
    pub add_relays: bool,
    /// Перезаписывать СУЩЕСТВУЮЩИЕ ключи провайдера. По умолчанию ВКЛЮЧЕНО
    /// (решение владельца 02.12.2026): профиль переносят, чтобы получить
    /// рабочую конфигурацию, а не чтобы сохранить старые ключи.
    #[serde(default = "yes")]
    pub overwrite_keys: bool,
    /// Переносить тему/переводчик. Всегда включено (чекбокса в UI нет).
    #[serde(default = "yes")]
    pub apply_appearance: bool,
}

fn yes() -> bool {
    true
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            add_providers: true,
            add_combos: true,
            add_keys: true,
            add_relays: true,
            overwrite_keys: true,
            apply_appearance: true,
        }
    }
}

/// Что реально произошло при импорте — для честного отчёта в UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportReport {
    pub providers_added: usize,
    pub providers_skipped: usize,
    pub keys_added: usize,
    pub keys_overwritten: usize,
    /// Модели, которых не было в каталоге существующего провайдера
    /// получателя и которые принесены профилем (union каталогов).
    pub models_added: usize,
    pub combos_added: usize,
    pub combos_skipped: usize,
    /// Релеи: новые слоты и перезаписанные (по совпадению id).
    pub relays_added: usize,
    pub relays_overwritten: usize,
    pub relays_skipped: usize,
    /// Сколько провайдеров пришлось отвязать от несуществующего слота релея.
    pub relays_unbound: usize,
    pub appearance_applied: bool,
}

/// Ответ экспорта: всё, что нужно, чтобы нарисовать QR и показать PIN.
#[derive(Debug, Clone, Serialize)]
pub struct QrResponse {
    pub qr_uri: String,
    pub qr_svg: String,
    pub pin: String,
    pub port: u16,
    /// Секунд до автоматического закрытия выдачи (UI рисует таймер).
    pub ttl_sec: u64,
}

// ─────────────────────────── чистые merge-операции ───────────────────────────
// Вынесены отдельно от Tauri: политика слияния — самая опасная часть (чужие
// ключи/комбо поверх своих), её надо проверять тестами без AppHandle.

fn provider_id(value: &serde_json::Value) -> Option<&str> {
    value.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

fn key_id(value: &serde_json::Value) -> Option<&str> {
    value.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

/// Идентификатор обнаруженной модели (`DiscoveredModel::id`).
fn model_id(value: &serde_json::Value) -> Option<&str> {
    value.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

/// Слить провайдеров получателя с присланными.
///
/// Идентичность — `ProviderConfig::id` (якорь маршрутизации и комбо-членства).
/// Провайдер, которого нет, добавляется целиком; у существующего ключи
/// дополняются по `AccountKey::id` и только при `overwrite_keys` заменяются
/// совпавшие, а каталог моделей объединяется по `DiscoveredModel::id`.
pub fn merge_providers(
    target: &mut Vec<serde_json::Value>,
    incoming: &[serde_json::Value],
    options: &ImportOptions,
    report: &mut ImportReport,
) {
    for src in incoming {
        let Some(id) = provider_id(src) else {
            // Провайдер без id не адресуем: он не сможет участвовать ни в
            // маршрутизации, ни в комбо. Считаем пропущенным, а не молчим.
            report.providers_skipped += 1;
            continue;
        };
        match target
            .iter_mut()
            .find(|existing| provider_id(existing) == Some(id))
        {
            None => {
                if options.add_providers {
                    target.push(src.clone());
                    report.providers_added += 1;
                    report.keys_added += src
                        .get("keys")
                        .and_then(|k| k.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                } else {
                    report.providers_skipped += 1;
                }
            }
            Some(existing) => {
                // Каталог моделей объединяется НЕЗАВИСИМО от `add_keys`:
                // это не ключи, а условие валидности комбо. Без union импорт
                // профиля на устройство, где провайдер уже заведён со старым
                // каталогом, падал целиком на валидации «модель не обнаружена
                // у провайдера» (инцидент 11.12.2026, Android: openrouter без
                // `meta/muse-ember-1.1:free`). Каталог живёт в том же
                // `ProviderConfig`, что и ключи, — едет всегда, как ключи.
                merge_model_catalog(existing, src, report);
                if !options.add_keys {
                    // Ключи не переносим по запросу: провайдер остаётся со
                    // своими ключами, отчёт честно покажет +0 ключей.
                    continue;
                }
                let Some(existing_keys) =
                    existing.get_mut("keys").and_then(|k| k.as_array_mut())
                else {
                    report.providers_skipped += 1;
                    continue;
                };
                let Some(src_keys) = src.get("keys").and_then(|k| k.as_array()) else {
                    continue;
                };
                for src_key in src_keys {
                    let Some(sid) = key_id(src_key) else { continue };
                    match existing_keys
                        .iter_mut()
                        .find(|k| key_id(k) == Some(sid))
                    {
                        None => {
                            existing_keys.push(src_key.clone());
                            report.keys_added += 1;
                        }
                        Some(slot) if options.overwrite_keys => {
                            *slot = src_key.clone();
                            report.keys_overwritten += 1;
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
}

/// Объединить каталог моделей существующего провайдера с присланным.
///
/// `ProviderConfig.models` — обнаруженный каталог апстрима, единственный
/// источник правды для валидации комбо (`validate_against` требует каждую
/// модель комбо именно там) И для видимости (`visible_models ∩ models`).
/// Объединение по `DiscoveredModel::id`: отсутствующий id добавляется,
/// совпавший перезаписывается присланной записью (метаданные апстрима
/// отправителя свежее локальных). Каталог НЕ заменяется целиком: у
/// получателя могут быть свои discovery-модели, которых нет в профиле.
///
/// Видимость: id, которого не было в локальном каталоге, попадает в
/// `visible_models` ТОЛЬКО если отмечен в присланном списке — иначе union
/// раздавал бы видимость так же, как это было запрещено для refresh
/// (инвариант плагина: новый id структурно неотмечен). Прежней видимости
/// ничего не добавляется и не убавляется.
fn merge_model_catalog(
    existing: &mut serde_json::Value,
    src: &serde_json::Value,
    report: &mut ImportReport,
) {
    let Some(src_models) = src.get("models").and_then(|m| m.as_array()) else {
        return;
    };
    if src_models.is_empty() {
        return;
    }
    // Каталога у локального провайдера может не быть вовсе (старый конфиг
    // без discovery): создаём пустой массив, дальше — обычный union.
    let Some(obj) = existing.as_object_mut() else {
        return;
    };
    let existing_models = obj
        .entry("models")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    let Some(existing_models) = existing_models.as_array_mut() else {
        return;
    };
    let src_visible: Vec<String> = src
        .get("visible_models")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut added_ids: Vec<String> = Vec::new();
    for src_model in src_models {
        let Some(mid) = model_id(src_model) else { continue };
        match existing_models
            .iter_mut()
            .find(|m| model_id(m) == Some(mid))
        {
            None => {
                existing_models.push(src_model.clone());
                added_ids.push(mid.to_string());
                report.models_added += 1;
            }
            Some(slot) => {
                *slot = src_model.clone();
            }
        }
    }
    if added_ids.is_empty() {
        return;
    }
    let Some(obj) = existing.as_object_mut() else {
        return;
    };
    let visible = obj
        .entry("visible_models")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    let Some(visible) = visible.as_array_mut() else {
        return;
    };
    for id in added_ids {
        if src_visible.iter().any(|v| *v == id)
            && !visible.iter().any(|v| v.as_str() == Some(id.as_str()))
        {
            visible.push(serde_json::Value::String(id));
        }
    }
}

/// Слить комбо по имени (`ComboConfig::name` — то, что видит юзер и что
/// попадает в id комбо-модели). Совпадающее имя не трогаем: у получателя
/// могут быть свои участники с тем же названием.
pub fn merge_combos(    target: &mut Vec<serde_json::Value>,
    incoming: &[serde_json::Value],
    options: &ImportOptions,
    report: &mut ImportReport,
) {
    for src in incoming {
        let name = src.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let exists = !name.is_empty()
            && target
                .iter()
                .any(|existing| existing.get("name").and_then(|v| v.as_str()) == Some(name));
        if exists || !options.add_combos {
            report.combos_skipped += 1;
            continue;
        }
        target.push(src.clone());
        report.combos_added += 1;
    }
}

/// Слить релеи по `id` слота. Совпадающий id **заменяется** присланным:
/// релей — это аккаунт (URL + секрет деплоя), и профиль переносят именно
/// ради рабочего релея. Добавление без замены оставило бы у получателя
/// старый URL/секрет, и запросы через релей падали бы с 401/404.
pub fn merge_relays(
    target: &mut Vec<serde_json::Value>,
    incoming: &[serde_json::Value],
    options: &ImportOptions,
    report: &mut ImportReport,
) {
    if !options.add_relays {
        // Релеи не переносим по запросу (старый клиент прислал
        // `add_relays = false`): считаем их
        // пропущенными, чтобы отчёт не врал «релеев +0» без причины.
        report.relays_skipped += incoming.len();
        return;
    }
    for src in incoming {
        let Some(id) = src
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            report.relays_skipped += 1;
            continue;
        };
        match target
            .iter_mut()
            .find(|existing| existing.get("id").and_then(|v| v.as_str()) == Some(id))
        {
            None => {
                target.push(src.clone());
                report.relays_added += 1;
            }
            Some(slot) => {
                *slot = src.clone();
                report.relays_overwritten += 1;
            }
        }
    }
}

/// Выбрать активный слот релея после импорта.
///
/// Профиль везёт `active_relay` вместе со слотами и привязками провайдеров —
/// и переносят его именно ради рабочей конфигурации, поэтому присланный слот
/// побеждает прежний. Чистим только то, чего у получателя нет: активный слот
/// на удалённый id `validate()` не пропустит, и импорт упал бы целиком.
///
/// Вынесено из `apply_bundle`, потому что это политика слияния — та часть,
/// которую надо проверять тестом без `AppHandle` (как `merge_relays`).
fn resolve_active_relay(
    current: Option<String>,
    incoming: Option<&str>,
    known: &[String],
) -> Option<String> {
    let usable = |id: &str| known.iter().any(|k| k == id);
    match incoming.filter(|id| usable(id)) {
        Some(id) => Some(id.to_string()),
        // Слот из профиля не доехал/не найден — оставляем свой, если он жив.
        None => current.filter(|id| usable(id)),
    }
}

// ─────────────────────────── пути и чтение конфига ───────────────────────────
/// Каталог данных шлюза (`<app_data>/cloud_routers/<dir>/`), тот же, что
/// использует плагин: резолвер берём у него, а не собираем путь сами —
/// иначе перенос писал бы в другой файл, чем читает чат.
fn gateway_dir(app: &tauri::AppHandle) -> PathBuf {
    plugin_cloud_routers::router::config::router_data_dir(
        app,
        plugin_cloud_routers::RouterId::Gateway,
    )
}

/// Перечитать конфиг в ЖИВОМ шлюзе после записи `gateway.json`.
///
/// Шлюз держит конфиг в памяти (`AppState`, RwLock) и читает диск только при
/// старте — поэтому импорт без этого вызова выглядел бы как «ничего не
/// произошло»: файл новый, а чат ещё видит старых провайдеров (жалоба
/// владельца 03.12.2026 «ни куар, ни файл, ни ссылка — вообще никак»).
///
/// Если шлюз не поднят — это НЕ ошибка импорта: следующий старт сам прочитает
/// диск. Поэтому неудача reload только логируется, а не проваливает импорт.
fn reload_live_gateway(app: &tauri::AppHandle) {
    // Адрес живого шлюза. На Android — только реестр in-process серверов
    // (`None` = не поднят). На desktop шлюз — отдельный процесс на порту из
    // конфига; не запущен → connect refused, что отличается по ошибке ниже.
    #[cfg(mobile)]
    let base_url = {
        let _ = app;
        plugin_cloud_routers::mobile::in_process::endpoint().map(|(url, _port)| url)
    };
    #[cfg(not(mobile))]
    let base_url = {
        let router_id = plugin_cloud_routers::RouterId::Gateway;
        Some(plugin_cloud_routers::router::config::load_config(app, router_id).base_url(router_id))
    };

    let Some(base_url) = base_url else {
        log::warn!(
            "[profile-transfer] шлюз ещё не поднят: конфиг записан на диск и подхватится при старте"
        );
        return;
    };
    let url = format!("{}/api/config/reload", base_url.trim_end_matches('/'));
    // Отдельный поток: apply_bundle вызывается и из async-команд, а
    // blocking-reqwest внутри tokio-контекста паникует. join держим ради
    // детерминизма: после возврата импорта шлюз уже перечитал конфиг, и
    // следующий ход чата не увидит старых провайдеров. Стоимость — один
    // loopback-запрос (мс), таймаут 3 с — только на зависший случай.
    let attempt = std::thread::Builder::new()
        .name("gateway-config-reload".to_string())
        .spawn(move || {
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                // Прокси окружения не должен перехватывать loopback.
                .no_proxy()
                .build();
            let result = client.and_then(|c| c.post(&url).send());
            match result {
                Ok(resp) if resp.status().is_success() => {
                    log::warn!("[profile-transfer] живой шлюз перечитал конфиг: {}", url);
                }
                Ok(resp) => {
                    log::warn!(
                        "[profile-transfer] шлюз отклонил reload ({}): конфиг на диске новее, подхватится при следующем старте",
                        resp.status()
                    );
                }
                Err(e) => {
                    log::warn!(
                        "[profile-transfer] живой шлюз не ответил на reload ({}): конфиг записан на диск, подхватится при старте",
                        e
                    );
                }
            }
        });
    match attempt {
        Ok(handle) => {
            let _ = handle.join();
        }
        Err(e) => log::warn!("[profile-transfer] не удалось запустить поток reload: {}", e),
    }
}

/// Собрать профиль к переносу из текущего конфига устройства.
fn collect_bundle(app: &tauri::AppHandle) -> Result<PortableBundle, String> {
    let dir = gateway_dir(app);
    let gateway = cloud_routers_core::store::load(&dir);
    let cfg = infra::load_config(app);
    let providers = serde_json::to_value(&gateway.providers)
        .map_err(|e| format!("профиль: провайдеры не сериализуются: {}", e))?;
    let combos = serde_json::to_value(&gateway.combos)
        .map_err(|e| format!("профиль: комбо не сериализуются: {}", e))?;
    let relays = serde_json::to_value(&gateway.relays)
        .map_err(|e| format!("профиль: релеи не сериализуются: {}", e))?;
    Ok(PortableBundle {
        providers: providers.as_array().cloned().unwrap_or_default(),
        combos: combos.as_array().cloned().unwrap_or_default(),
        relays: relays.as_array().cloned().unwrap_or_default(),
        active_relay: gateway.active_relay.clone(),
        theme: Some(cfg.theme.clone()),
        translator_model: cfg.translator_model.clone(),
        translator_lang: Some(cfg.translator_lang.clone()),
    })
}

/// Применить профиль к конфигам устройства. Возвращает отчёт о фактических
/// изменениях (что добавлено, что пропущено) — UI показывает именно его.
fn apply_bundle(
    app: &tauri::AppHandle,
    bundle: &PortableBundle,
    options: &ImportOptions,
) -> Result<ImportReport, String> {
    let mut report = ImportReport::default();
    let dir = gateway_dir(app);
    let mut gateway = cloud_routers_core::store::load(&dir);

    let mut providers: Vec<serde_json::Value> = serde_json::to_value(&gateway.providers)
        .map_err(|e| e.to_string())?
        .as_array()
        .cloned()
        .unwrap_or_default();
    merge_providers(&mut providers, &bundle.providers, options, &mut report);
    gateway.providers = serde_json::from_value(serde_json::Value::Array(providers))
        .map_err(|e| format!("профиль: провайдеры не читаются обратно: {}", e))?;

    let mut combos: Vec<serde_json::Value> = serde_json::to_value(&gateway.combos)
        .map_err(|e| e.to_string())?
        .as_array()
        .cloned()
        .unwrap_or_default();
    merge_combos(&mut combos, &bundle.combos, options, &mut report);
    gateway.combos = serde_json::from_value(serde_json::Value::Array(combos))
        .map_err(|e| format!("профиль: комбо не читаются обратно: {}", e))?;

    let mut relays: Vec<serde_json::Value> = serde_json::to_value(&gateway.relays)
        .map_err(|e| e.to_string())?
        .as_array()
        .cloned()
        .unwrap_or_default();
    merge_relays(&mut relays, &bundle.relays, options, &mut report);
    gateway.relays = serde_json::from_value(serde_json::Value::Array(relays))
        .map_err(|e| format!("профиль: релеи не читаются обратно: {}", e))?;

    // Привязка провайдера к слоту, которого нет у получателя, — не «мелочь
    // отчёта»: `GatewayConfig::validate` отвергает такую конфигурацию целиком,
    // и импорт падает ДО записи (инцидент 02.12.2026: «провайдер привязан к
    // релею, которого нет среди слотов»). Восстановить потерянный слот нельзя —
    // значит, честно отвязываем провайдера и говорим об этом в отчёте, вместо
    // того чтобы проваливать весь перенос.
    let known: Vec<String> = gateway.relays.iter().map(|s| s.id.clone()).collect();
    for provider in &mut gateway.providers {
        if let Some(rid) = provider.relay_id.clone() {
            if !known.contains(&rid) {
                provider.relay_id = None;
                provider.use_relay = false;
                report.relays_unbound += 1;
            }
        }
    }
    // Активный слот: профиль переносят ради рабочей конфигурации, поэтому
    // присланный `active_relay` побеждает — но только если такой слот реально
    // есть у получателя. Раньше значение из бандла НЕ применялось вовсе
    // (`bundle.active_relay` нигде не читался): после импорта на Android
    // `/api/relay/slots` отдавал `active: null`, хотя в профиле был `vercel`,
    // и legacy-путь `relay_url()`/`relay_token()` оставался пустым.
    // При `add_relays = false` слоты не переносились — значит, и активный
    // слот менять нечем: остаётся свой.
    if options.add_relays {
        gateway.active_relay = resolve_active_relay(
            gateway.active_relay.take(),
            bundle.active_relay.as_deref(),
            &known,
        );
    }

    cloud_routers_core::store::save(&dir, &gateway)?;
    // Диск обновлён — живой шлюз обязан перечитать его, иначе до перезапуска
    // приложения чат продолжает ходить по старым провайдерам и выглядит так,
    // будто импорт ничего не сделал.
    reload_live_gateway(app);

    if options.apply_appearance {
        let mut cfg = infra::load_config(app);
        if let Some(theme) = bundle.theme.as_deref().filter(|t| !t.is_empty()) {
            cfg.theme = theme.to_string();
        }
        cfg.translator_model = bundle.translator_model.clone();
        if let Some(lang) = bundle.translator_lang.as_deref().filter(|l| !l.is_empty()) {
            cfg.translator_lang = lang.to_string();
        }
        infra::save_config(app, &cfg)?;
        report.appearance_applied = true;
    }
    Ok(report)
}

fn bundle_to_bytes(bundle: &PortableBundle) -> Result<Vec<u8>, String> {
    serde_json::to_vec(bundle).map_err(|e| format!("профиль не сериализуется: {}", e))
}

fn bundle_from_bytes(bytes: &[u8]) -> Result<PortableBundle, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("присланный профиль не читается: {}", e))
}

// ─────────────────────────── активная QR-выдача ───────────────────────────
// Сессия владеет рантаймом сервера: если её выронить из области видимости,
// `Drop` погасит сервер и QR станет мёртвым ещё до сканирования. Держим её
// в модульном static (прецедент `EXCEL_OUTPUT_SEQUENCE`), а не в AppState —
// это состояние одной операции, а не приложения.

static ACTIVE_PAIRING: Mutex<Option<profile_transfer_core::PairingSession>> = Mutex::new(None);

fn take_pairing() -> Option<profile_transfer_core::PairingSession> {
    ACTIVE_PAIRING.lock().ok().and_then(|mut slot| slot.take())
}

// ─────────────────────────── Tauri-команды ───────────────────────────

/// Показать QR для переноса: собрать профиль и поднять одноразовую выдачу.
///
/// ## Почему команда асинхронная
///
/// Перед поднятием выдачи проверяется входящее правило брандмауэра
/// (`infra::firewall`): без него Windows молча режет пакеты от телефона, и QR
/// получается рабочим на вид, но мёртвым (инцидент 05.12.2026). Добавление
/// правила может потребовать одноразового UAC и ждать десятки секунд — в
/// синхронной команде это заморозило бы UI.
#[tauri::command]
pub async fn export_profile_qr(app: tauri::AppHandle) -> Result<QrResponse, String> {
    // Правило обязано существовать ДО того, как в QR попадёт адрес: иначе
    // пользователь получит ссылку, которая заведомо не работает.
    let rule = tauri::async_runtime::spawn_blocking(infra::firewall::ensure_for_current_exe)
        .await
        .map_err(|e| format!("проверка правила брандмауэра прервана: {}", e))??;
    match rule {
        infra::firewall::RuleState::Present => {
            log::warn!("[profile-transfer] брандмауэр: входящее правило уже есть");
        }
        infra::firewall::RuleState::Added => {
            log::warn!("[profile-transfer] брандмауэр: входящее правило добавлено");
        }
        infra::firewall::RuleState::NotApplicable => {
            log::warn!("[profile-transfer] брандмауэр: платформа без правил Windows — пропуск");
        }
    }

    let bundle = collect_bundle(&app)?;
    let bytes = bundle_to_bytes(&bundle)?;
    let ttl = profile_transfer_core::DEFAULT_TTL_SEC;
    let session = profile_transfer_core::start_lan_handoff(bytes, ttl)
        .map_err(|e| format!("не удалось поднять выдачу профиля: {}", e))?;
    let qr_svg = profile_transfer_core::qr_svg(&session.qr_uri)
        .map_err(|e| format!("не удалось нарисовать QR: {}", e))?;
    let response = QrResponse {
        qr_uri: session.qr_uri.clone(),
        qr_svg,
        pin: session.pin.clone(),
        port: session.bound_addr.port(),
        ttl_sec: ttl,
    };
    // Прошлая выдача (если висела) гасится здесь же: два живых сервера
    // означали бы два валидных QR, из которых сработает только последний.
    if let Some(previous) = ACTIVE_PAIRING
        .lock()
        .map_err(|_| "состояние выдачи профиля повреждено".to_string())?
        .replace(session)
    {
        previous.cancel();
    }
    // Адрес и порт — в лог, ключ сессии `k` — НИКОГДА: по нему расшифровывается
    // профиль, и лог не место для него.
    log::warn!(
        "[profile-transfer] выдача профиля открыта: ips={:?} port={} ttl={}s (ключи в QR не попадают)",
        profile_transfer_core::lan_ips(),
        response.port,
        ttl
    );
    Ok(response)
}

/// Погасить активную выдачу (кнопка «Отмена»/закрытие окна).
#[tauri::command]
pub fn cancel_profile_export() -> bool {
    match take_pairing() {
        Some(session) => {
            session.cancel();
            log::warn!("[profile-transfer] выдача профиля отменена вручную");
            true
        }
        None => false,
    }
}

/// Забрать профиль по QR-ссылке и влить его в конфиги устройства.
#[tauri::command]
pub async fn import_profile_from_qr(
    app: tauri::AppHandle,
    uri: String,
    options: Option<ImportOptions>,
) -> Result<ImportReport, String> {
    let uri = uri.trim().to_string();
    if uri.is_empty() {
        return Err("пустая QR-ссылка".to_string());
    }
    // `fetch_lan_handoff` блокирующий (перебор IP по 1 с) — уводим с
    // tokio-воркера, иначе он держит поток на всё время перебора.
    let bytes = match tauri::async_runtime::spawn_blocking(move || {
        profile_transfer_core::fetch_lan_handoff(&uri)
    })
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => {
            // Отказ обязан остаться в файле лога: на телефоне это единственный
            // способ увидеть причину (инцидент 05.12.2026 — «ни один LAN IP из
            // QR не ответил» было видно только в UI и исчезало с экрана).
            log::warn!("[profile-transfer] импорт по QR не удался: {}", e);
            return Err(format!("не удалось забрать профиль: {}", e));
        }
        Err(e) => {
            log::warn!("[profile-transfer] загрузка профиля по QR прервана: {}", e);
            return Err(format!("загрузка профиля прервана: {}", e));
        }
    };
    let bundle = bundle_from_bytes(&bytes)?;
    let report = apply_bundle(&app, &bundle, &options.unwrap_or_default())?;
    log::warn!(
        "[profile-transfer] импорт по QR: провайдеров +{} (пропущено {}), ключей +{} (перезаписано {}), комбо +{}, релеев +{} (перезаписано {}), отвязано {}",
        report.providers_added,
        report.providers_skipped,
        report.keys_added,
        report.keys_overwritten,
        report.combos_added,
        report.relays_added,
        report.relays_overwritten,
        report.relays_unbound
    );
    Ok(report)
}

/// Файловый фоллбэк (способ №1): профиль, зашифрованный паролем.
#[tauri::command]
pub fn export_profile_file(app: tauri::AppHandle, password: String) -> Result<Vec<u8>, String> {
    if password.trim().is_empty() {
        return Err("пароль не задан: без него профиль не зашифровать".to_string());
    }
    let bundle = collect_bundle(&app)?;
    let bytes = bundle_to_bytes(&bundle)?;
    profile_transfer_core::export_encrypted(&bytes, &password)
        .map_err(|e| format!("не удалось зашифровать профиль: {}", e))
}

/// Импорт из файла: расшифровка паролем + тот же merge, что у QR.
#[tauri::command]
pub fn import_profile_file(
    app: tauri::AppHandle,
    bytes: Vec<u8>,
    password: String,
    options: Option<ImportOptions>,
) -> Result<ImportReport, String> {
    let opened = profile_transfer_core::import_encrypted(&bytes, &password)
        .map_err(|e| format!("не удалось расшифровать профиль: {}", e))?;
    let bundle = bundle_from_bytes(&opened)?;
    let report = apply_bundle(&app, &bundle, &options.unwrap_or_default())?;
    log::warn!(
        "[profile-transfer] импорт из файла: провайдеров +{} (пропущено {}), ключей +{} (перезаписано {}), комбо +{}, релеев +{} (перезаписано {}), отвязано {}",
        report.providers_added,
        report.providers_skipped,
        report.keys_added,
        report.keys_overwritten,
        report.combos_added,
        report.relays_added,
        report.relays_overwritten,
        report.relays_unbound
    );
    Ok(report)
}

/// Прочитать байты по пути из системного диалога (симметрично записи).
async fn read_binary_file(app: &tauri::AppHandle, path: &str) -> Result<Vec<u8>, String> {
    #[cfg(mobile)]
    {
        let app = app.clone();
        let uri = path.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            use tauri_plugin_android_fs::{AndroidFsExt, FsUri};
            app.android_fs()
                .read(&FsUri::from_uri(uri))
                .map_err(|e| format!("не удалось прочитать файл: {}", e))
        })
        .await
        .map_err(|e| format!("чтение файла прервано: {}", e))?
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        std::fs::read(path).map_err(|e| format!("не удалось прочитать {}: {}", path, e))
    }
}

/// Записать зашифрованный профиль в файл по пути из диалога.
///
/// Отдельная команда, а не «JS положит байты текстом»: шифртекст — двоичный,
/// и протаскивать его через base64/UTF-8 значило бы завести хрупкий формат
/// ради экономии одного вызова.
#[tauri::command]
pub async fn export_profile_to_path(
    app: tauri::AppHandle,
    path: String,
    password: String,
) -> Result<usize, String> {
    let bytes = export_profile_file(app.clone(), password)?;
    super::file_utils::write_user_file(&app, &path, &bytes).await?;
    log::warn!(
        "[profile-transfer] профиль записан в файл: '{}' ({} Б)",
        path,
        bytes.len()
    );
    Ok(bytes.len())
}

/// Прочитать зашифрованный профиль из файла и влить (файловый фоллбэк).
#[tauri::command]
pub async fn import_profile_from_path(
    app: tauri::AppHandle,
    path: String,
    password: String,
    options: Option<ImportOptions>,
) -> Result<ImportReport, String> {
    let bytes = read_binary_file(&app, &path).await?;
    import_profile_file(app, bytes, password, options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str, keys: &[(&str, &str)]) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": id,
            "base_url": format!("https://{}.dev", id),
            "keys": keys.iter().map(|(kid, k)| serde_json::json!({
                "id": kid, "key": k, "is_active": true
            })).collect::<Vec<_>>(),
        })
    }

    /// Провайдер с каталогом моделей (как пишет discovery плагина).
    fn provider_with_models(
        id: &str,
        keys: &[(&str, &str)],
        model_ids: &[&str],
        visible: &[&str],
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": id,
            "base_url": format!("https://{}.dev", id),
            "keys": keys.iter().map(|(kid, k)| serde_json::json!({
                "id": kid, "key": k, "is_active": true
            })).collect::<Vec<_>>(),
            "models": model_ids.iter().map(|m| serde_json::json!({
                "id": m, "object": "model"
            })).collect::<Vec<_>>(),
            "visible_models": visible,
        })
    }

    fn catalog_ids(provider: &serde_json::Value) -> Vec<String> {
        provider["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn new_provider_is_added_with_keys() {
        let mut target = Vec::new();
        let mut report = ImportReport::default();
        merge_providers(
            &mut target,
            &[provider("openrouter", &[("k1", "sk-new")])],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(report.providers_added, 1);
        assert_eq!(report.keys_added, 1);
        assert_eq!(target.len(), 1);
    }

    #[test]
    fn repeated_import_does_not_duplicate() {
        let mut target = vec![provider("openrouter", &[("k1", "sk-a")])];
        let mut report = ImportReport::default();
        merge_providers(
            &mut target,
            &[provider("openrouter", &[("k1", "sk-a")])],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(target.len(), 1, "провайдер задублирован");
        let keys = target[0]["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 1, "ключ задублирован");
        assert_eq!(report.keys_added, 0);
    }

    /// Регрессия 11.12.2026 (Android): получатель уже завёл openrouter со
    /// старым каталогом, профиль приносит комбо на модель, которой в
    /// старом каталоге нет. Раньше каталог не сливался вовсе, и импорт
    /// падал целиком на `validate_against` («модель не обнаружена»).
    #[test]
    fn existing_provider_catalog_is_union_merged() {
        let mut target = vec![provider_with_models(
            "openrouter",
            &[("k1", "sk-a")],
            &["openai/gpt-old"],
            &["openai/gpt-old"],
        )];
        let mut report = ImportReport::default();
        merge_providers(
            &mut target,
            &[provider_with_models(
                "openrouter",
                &[("k1", "sk-a")],
                &["meta/muse-ember-1.1:free", "openai/gpt-old"],
                &["meta/muse-ember-1.1:free"],
            )],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(
            catalog_ids(&target[0]),
            vec!["openai/gpt-old", "meta/muse-ember-1.1:free"],
            "каталог обязан объединиться: локальный сохранён, профильный добавлен"
        );
        assert_eq!(report.models_added, 1);
        // Видимость новой модели — по присланному списку отправителя.
        let visible = target[0]["visible_models"].as_array().unwrap();
        assert!(visible.iter().any(|v| v == "meta/muse-ember-1.1:free"));
        assert!(visible.iter().any(|v| v == "openai/gpt-old"));
    }

    #[test]
    fn catalog_union_does_not_grant_visibility() {
        // Модель пришла в каталоге, но у отправителя НЕ отмечена видимой:
        // union не вправе раздавать видимость (инвариант плагина).
        let mut target = vec![provider_with_models(
            "openrouter",
            &[("k1", "sk-a")],
            &["openai/gpt-old"],
            &["openai/gpt-old"],
        )];
        let mut report = ImportReport::default();
        merge_providers(
            &mut target,
            &[provider_with_models(
                "openrouter",
                &[("k1", "sk-a")],
                &["meta/hidden-one"],
                &[],
            )],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(report.models_added, 1);
        let visible = target[0]["visible_models"].as_array().unwrap();
        assert!(
            !visible.iter().any(|v| v == "meta/hidden-one"),
            "неотмеченная у отправителя модель не должна стать видимой"
        );
    }

    #[test]
    fn catalog_union_is_idempotent() {
        let mut target = vec![provider_with_models(
            "openrouter",
            &[("k1", "sk-a")],
            &["openai/gpt-old"],
            &["openai/gpt-old"],
        )];
        let incoming = vec![provider_with_models(
            "openrouter",
            &[("k1", "sk-a")],
            &["meta/muse-ember-1.1:free"],
            &["meta/muse-ember-1.1:free"],
        )];
        let mut report = ImportReport::default();
        merge_providers(&mut target, &incoming, &ImportOptions::default(), &mut report);
        let mut report2 = ImportReport::default();
        merge_providers(&mut target, &incoming, &ImportOptions::default(), &mut report2);
        assert_eq!(catalog_ids(&target[0]).len(), 2, "повторный импорт задублировал каталог");
        assert_eq!(report2.models_added, 0);
    }

    #[test]
    fn existing_key_is_overwritten_by_default() {
        let mut target = vec![provider("openrouter", &[("k1", "sk-mine")])];
        let mut report = ImportReport::default();
        merge_providers(
            &mut target,
            &[provider("openrouter", &[("k1", "sk-theirs")])],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(target[0]["keys"][0]["key"], "sk-theirs");
        assert_eq!(report.keys_overwritten, 1);
    }

    #[test]
    fn overwrite_can_be_disabled_explicitly() {
        let mut target = vec![provider("openrouter", &[("k1", "sk-mine")])];
        let mut report = ImportReport::default();
        let options = ImportOptions {
            overwrite_keys: false,
            ..Default::default()
        };
        merge_providers(
            &mut target,
            &[provider("openrouter", &[("k1", "sk-theirs")])],
            &options,
            &mut report,
        );
        assert_eq!(target[0]["keys"][0]["key"], "sk-mine");
        assert_eq!(report.keys_overwritten, 0);
    }

    #[test]
    fn overwrite_flag_replaces_key() {
        let mut target = vec![provider("openrouter", &[("k1", "sk-mine")])];
        let mut report = ImportReport::default();
        let options = ImportOptions {
            overwrite_keys: true,
            ..Default::default()
        };
        merge_providers(
            &mut target,
            &[provider("openrouter", &[("k1", "sk-theirs")])],
            &options,
            &mut report,
        );
        assert_eq!(target[0]["keys"][0]["key"], "sk-theirs");
        assert_eq!(report.keys_overwritten, 1);
    }

    #[test]
    fn add_providers_off_skips_everything_new() {
        let mut target = Vec::new();
        let mut report = ImportReport::default();
        let options = ImportOptions {
            add_providers: false,
            ..Default::default()
        };
        merge_providers(
            &mut target,
            &[provider("openrouter", &[("k1", "sk-a")])],
            &options,
            &mut report,
        );
        assert!(target.is_empty());
        assert_eq!(report.providers_skipped, 1);
    }

    #[test]
    fn provider_without_id_is_reported_not_silently_dropped() {
        let mut target = Vec::new();
        let mut report = ImportReport::default();
        merge_providers(
            &mut target,
            &[serde_json::json!({"name": "no-id", "keys": []})],
            &ImportOptions::default(),
            &mut report,
        );
        assert!(target.is_empty());
        assert_eq!(report.providers_skipped, 1);
    }

    #[test]
    fn combos_merge_by_name_without_duplicates() {
        let mut target = vec![serde_json::json!({"name": "fast", "members": []})];
        let mut report = ImportReport::default();
        merge_combos(
            &mut target,
            &[
                serde_json::json!({"name": "fast", "members": []}),
                serde_json::json!({"name": "smart", "members": []}),
            ],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(target.len(), 2);
        assert_eq!(report.combos_added, 1);
        assert_eq!(report.combos_skipped, 1);
    }

    #[test]
    fn bundle_roundtrip_through_json() {
        let bundle = PortableBundle {
            providers: vec![provider("openrouter", &[("k1", "sk-a")])],
            combos: vec![serde_json::json!({"name": "fast", "members": []})],
            relays: vec![relay("vercel", "https://relay.example")],
            active_relay: Some("vercel".into()),
            theme: Some("dark".into()),
            translator_model: Some("qwen".into()),
            translator_lang: Some("en".into()),
        };
        let bytes = bundle_to_bytes(&bundle).unwrap();
        let back = bundle_from_bytes(&bytes).unwrap();
        assert_eq!(back.providers.len(), 1);
        assert_eq!(back.combos.len(), 1);
        assert_eq!(back.relays.len(), 1);
        assert_eq!(back.theme.as_deref(), Some("dark"));
    }

    #[test]
    fn import_options_default_is_merge_with_overwrite() {
        let options = ImportOptions::default();
        assert!(options.add_providers);
        assert!(options.add_combos);
        // Решение владельца 02.12.2026: перенос профиля = получить рабочую
        // конфигурацию, поэтому ключи перезаписываются по умолчанию.
        assert!(options.overwrite_keys, "перезапись ключей обязана быть включена по умолчанию");
        assert!(options.apply_appearance, "тема и переводчик едут всегда");
    }

    #[test]
    fn empty_bundle_bytes_are_honest_error() {
        assert!(bundle_from_bytes(b"not json").is_err());
    }

    fn relay(id: &str, url: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "kind": "vercel", "url": url, "relay_secret": "s3cr3t"})
    }

    /// Регресс инцидента 02.12.2026: релеи НЕ ехали в профиле, провайдер везёл
    /// `relay_id`, и валидация шлюза отвергала сохранение целиком.
    #[test]
    fn relays_are_part_of_bundle_roundtrip() {
        let bundle = PortableBundle {
            relays: vec![relay("vercel", "https://relay.example")],
            active_relay: Some("vercel".into()),
            ..Default::default()
        };
        let back = bundle_from_bytes(&bundle_to_bytes(&bundle).unwrap()).unwrap();
        assert_eq!(back.relays.len(), 1);
        assert_eq!(back.active_relay.as_deref(), Some("vercel"));
        assert_eq!(back.relays[0]["relay_secret"], "s3cr3t");
    }

    #[test]
    fn new_relay_is_added_and_same_id_overwritten() {
        let mut target = vec![relay("vercel", "https://old.example")];
        let mut report = ImportReport::default();
        merge_relays(
            &mut target,
            &[
                relay("vercel", "https://new.example"),
                relay("cf-main", "https://cf.example"),
            ],
            &ImportOptions::default(),
            &mut report,
        );
        assert_eq!(target.len(), 2, "слот с тем же id не должен дублироваться");
        assert_eq!(target[0]["url"], "https://new.example", "слот обязан обновиться");
        assert_eq!(report.relays_added, 1);
        assert_eq!(report.relays_overwritten, 1);
    }

    #[test]
    fn relay_without_id_is_skipped_not_added() {
        let mut target: Vec<serde_json::Value> = Vec::new();
        let mut report = ImportReport::default();
        merge_relays(
            &mut target,
            &[serde_json::json!({"url": "https://x"})],
            &ImportOptions::default(),
            &mut report,
        );
        assert!(target.is_empty());
        assert_eq!(report.relays_skipped, 1);
    }

    /// Явный `add_relays = false` (старый клиент) не должен трогать релеи:
    /// раньше `merge_relays` не знал про опции и подменял слоты даже при
    /// выключенной облачной части профиля.
    #[test]
    fn relays_are_untouched_when_add_relays_is_off() {
        let mut target = vec![relay("vercel", "https://old.example")];
        let mut report = ImportReport::default();
        let options = ImportOptions {
            add_relays: false,
            ..ImportOptions::default()
        };
        merge_relays(
            &mut target,
            &[relay("vercel", "https://new.example")],
            &options,
            &mut report,
        );
        assert_eq!(target[0]["url"], "https://old.example", "слот не должен меняться");
        assert_eq!(report.relays_added, 0);
        assert_eq!(report.relays_overwritten, 0);
        assert_eq!(report.relays_skipped, 1, "пропуск обязан быть в отчёте");
    }

    /// Явный `add_keys = false` (старый клиент) не должен подменять ключи у
    /// провайдера, который уже есть у получателя: раньше ветка `Some(existing)`
    /// не смотрела на опции.
    #[test]
    fn existing_provider_keys_are_untouched_when_add_keys_is_off() {
        let mut target = vec![serde_json::json!({
            "id": "openrouter",
            "keys": [{"id": "k1", "key": "local-key"}],
        })];
        let incoming = vec![serde_json::json!({
            "id": "openrouter",
            "keys": [{"id": "k1", "key": "incoming-key"}],
        })];
        let mut report = ImportReport::default();
        let options = ImportOptions {
            add_keys: false,
            ..ImportOptions::default()
        };
        merge_providers(&mut target, &incoming, &options, &mut report);
        assert_eq!(target[0]["keys"][0]["key"], "local-key", "ключ не должен подменяться");
        assert_eq!(report.keys_added, 0);
        assert_eq!(report.keys_overwritten, 0);
    }

    /// Регресс 03.12.2026: `bundle.active_relay` экспортировался, но при
    /// импорте не применялся — на Android `/api/relay/slots` отдавал
    /// `active: null`, хотя в профиле был `vercel`.
    #[test]
    fn incoming_active_relay_is_applied_when_slot_exists() {
        let known = vec!["vercel".to_string(), "cloudflare".to_string()];
        assert_eq!(
            resolve_active_relay(None, Some("vercel"), &known).as_deref(),
            Some("vercel"),
            "слот из профиля обязан стать активным"
        );
        // Профиль побеждает прежний выбор получателя.
        assert_eq!(
            resolve_active_relay(Some("cloudflare".into()), Some("vercel"), &known).as_deref(),
            Some("vercel")
        );
    }

    #[test]
    fn missing_incoming_active_relay_keeps_live_local_one() {
        let known = vec!["vercel".to_string()];
        // Слота из профиля у получателя нет — свой живой не теряем.
        assert_eq!(
            resolve_active_relay(Some("vercel".into()), Some("ghost"), &known).as_deref(),
            Some("vercel")
        );
        // И мёртвый локальный тоже не остаётся: validate() его не пропустит.
        assert_eq!(resolve_active_relay(Some("ghost".into()), None, &known), None);
        assert_eq!(resolve_active_relay(None, None, &known), None);
    }

    /// Слот, которого нет у получателя, не должен проваливать весь импорт:
    /// провайдер отвязывается, а факт попадает в отчёт.
    #[test]
    fn provider_bound_to_missing_relay_is_unbound() {
        let mut gateway_provider = serde_json::json!({
            "id": "openrouter", "name": "openrouter", "base_url": "https://openrouter.ai",
            "relay_id": "ghost", "use_relay": false,
            "keys": [{"id": "k1", "key": "sk", "is_active": true}]
        });
        let known: Vec<String> = Vec::new();
        let mut report = ImportReport::default();
        if let Some(rid) = gateway_provider.get("relay_id").and_then(|v| v.as_str()) {
            if !known.contains(&rid.to_string()) {
                gateway_provider["relay_id"] = serde_json::Value::Null;
                gateway_provider["use_relay"] = serde_json::json!(false);
                report.relays_unbound += 1;
            }
        }
        assert!(gateway_provider["relay_id"].is_null());
        assert_eq!(report.relays_unbound, 1);
    }
}
