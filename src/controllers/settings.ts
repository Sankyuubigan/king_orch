import { invoke } from "@tauri-apps/api/core";
import { isMobilePlatform } from "../services";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { getAllCapabilities, getModelParams, resetModelParams, setModelParams } from "@my-tauri-plugins/plugin-llama-engine";
import { getCombos as getCloudRouterCombos, type ComboInfo } from "@my-tauri-plugins/plugin-cloud-routers";
import { store } from "../store";
import { bus } from "../events";
import { showToast } from "../ui";
import { setTelemetryEnabled, trackError } from "../telemetry";
import { logFront } from "@my-tauri-plugins/plugin-logs";
import { CLOUD_ROUTER_PREFIXES, isCloudModelPath } from "../utils";
import { resolveVisibilityAgainstCatalog } from "../utils/agent-visibility";
import { getActiveChatController } from "./tabs";

export interface SettingsElements {
  maxGenSlider: HTMLInputElement; maxGenValue: HTMLElement;
  themeSelect: HTMLSelectElement;
  cardLayoutSelect: HTMLSelectElement;
  tempSlider: HTMLInputElement; tempValue: HTMLElement;
  topkSlider: HTMLInputElement; topkValue: HTMLElement;
  toppSlider: HTMLInputElement; toppValue: HTMLElement;
  minpSlider: HTMLInputElement; minpValue: HTMLElement;
  reppenSlider: HTMLInputElement; reppenValue: HTMLElement;
  prespenSlider: HTMLInputElement; prespenValue: HTMLElement;
  btnResetParams: HTMLButtonElement;
  chkShowAdvanced: HTMLInputElement;
  chkErrorReports: HTMLInputElement;
  translatorModelSelect: HTMLSelectElement;
  translatorLangSelect: HTMLSelectElement;
  chatFontSlider: HTMLInputElement;
  chatFontValue: HTMLElement;
  dataDirDisplay: HTMLElement;
  btnChangeDataDir: HTMLButtonElement;
  // E2 (PRP 261128_0153): ПК-хост — телефон как пульт к ПК.
  remoteHostUrl: HTMLInputElement;
  remoteHostKey: HTMLInputElement;
  remoteHostModel: HTMLInputElement;
  btnRemoteHostSave: HTMLButtonElement;
  btnRemoteHostClear: HTMLButtonElement;
}

export class SettingsController {
  private el: SettingsElements;
  /// Кэш комбо облачных роутеров — пишем в store.cloudRouterCombos.
  private cloudRouterCombos: Record<string, ComboInfo[]> = {};
  private cloudRouterCombosRequested = false;

  constructor(el: SettingsElements) {
    this.el = el;
    // Раскладку применяем до бинда: селект уже должен показывать актуальный
    // режим, а не дефолт из разметки. Ключ берём из <html data-card-layout-cache-key>
    // по образцу data-theme-cache-key — путь в разметке меняется в одном месте.
    this.restoreCardLayout();
    this.bindDomEvents();
    this.bindBusEvents();
    window.addEventListener("cloud-routers:combos-changed", (e) => {
      const detail = (e as CustomEvent<{ router?: string; combos?: ComboInfo[] }>).detail;
      if (detail && detail.router && Array.isArray(detail.combos)) {
        this.cloudRouterCombos[detail.router] = detail.combos;
        store.cloudRouterCombos[detail.router] = detail.combos.map(c => ({ name: c.name, models: c.models || [] }));
        bus.emit("model-catalog-changed");
        return;
      }
      void this.refreshCloudRouterCombos();
    });
  }

  /**
   * Загрузка параметров сэмплинга текущей модели в общие слайдеры.
   * Модель берётся из АКТИВНОЙ чат-вкладки (селекты моделей — per-tab).
   */
  async loadModelParams() {
    const p = getActiveChatController()?.modelSelectValue ?? store.lastModel;
    if (!p) return;
    // Комбо облачных роутеров — облачная модель: локальные параметры сэмплинга не храним.
    if (isCloudModelPath(p)) return;
    let params: any;
    try {
      params = await getModelParams(p);
    } catch (e) {
      showToast(`Не удалось прочитать параметры модели: ${e}`, "error");
      return;
    }
    store.currentModelParams = params;
    this.el.tempSlider.value = params.temperature; this.el.tempValue.innerText = params.temperature;
    this.el.topkSlider.value = params.top_k; this.el.topkValue.innerText = params.top_k;
    this.el.toppSlider.value = params.top_p; this.el.toppValue.innerText = params.top_p;
    this.el.minpSlider.value = params.min_p; this.el.minpValue.innerText = params.min_p;
    this.el.reppenSlider.value = params.repetition_penalty; this.el.reppenValue.innerText = params.repetition_penalty;
    this.el.prespenSlider.value = params.presence_penalty; this.el.prespenValue.innerText = params.presence_penalty;
  }

  private async saveModelParams() {
    const p = getActiveChatController()?.modelSelectValue ?? store.lastModel;
    if (!p) return;
    if (isCloudModelPath(p)) return;
    const base = store.currentModelParams;
    await setModelParams(p, {
      temperature: parseFloat(this.el.tempSlider.value),
      top_k: parseInt(this.el.topkSlider.value, 10),
      top_p: parseFloat(this.el.toppSlider.value),
      min_p: parseFloat(this.el.minpSlider.value),
      repetition_penalty: parseFloat(this.el.reppenSlider.value),
      presence_penalty: parseFloat(this.el.prespenSlider.value),
      dry_multiplier: base?.dry_multiplier ?? 0.0,
      dry_base: base?.dry_base ?? 1.75,
      dry_allowed_length: base?.dry_allowed_length ?? 2,
      dry_penalty_last_n: base?.dry_penalty_last_n ?? 0,
      xtc_probability: base?.xtc_probability ?? 0.0,
      xtc_threshold: base?.xtc_threshold ?? 0.1,
    });
  }

  private async resetDefaults() {
    try {
      const model = getActiveChatController()?.modelSelectValue ?? store.lastModel;
      const modelReset = model && !isCloudModelPath(model)
        ? (async () => {
            await resetModelParams(model);
            await this.loadModelParams();
          })()
        : Promise.resolve();
      const [_, maxGen] = await Promise.all([
        modelReset,
        invoke<number>("reset_max_gen_tokens"),
      ]);
      this.el.maxGenSlider.value = String(maxGen);
      this.el.maxGenValue.innerText = String(maxGen);
      showToast("Параметры сброшены.", "success");
    } catch (e) {
      showToast(`Не удалось сбросить параметры: ${e}`, "error");
      void trackError("settings.resetDefaults", e);
    }
  }

  /// Загружает актуальные возможности всех моделей (живой
  /// `get_all_capabilities` плагина, единый источник правды) и пишет в Store —
  /// дропдауны всех чат-вкладок перерисовываются из store.capabilities.
  private async refreshCapabilities() {
    try {
      store.capabilities = await getAllCapabilities();
    } catch (_) { store.capabilities = {}; }
    bus.emit("model-catalog-changed");
  }

  /// Ленивая подгрузка комбо облачных роутеров: запрашиваем с сервера (поднимает его,
  /// только если включён автозапуск). Результат кэшируем.
  private async ensureCloudRouterCombos() {
    if (this.cloudRouterCombosRequested) return;
    await this.refreshCloudRouterCombos();
  }

  /// Перечитывает комбо облачных роутеров и пишет в store.cloudRouterCombos.
  private async refreshCloudRouterCombos() {
    this.cloudRouterCombosRequested = true;
    try {
      for (const router of Object.keys(CLOUD_ROUTER_PREFIXES)) {
        // G5: 9Router на Android не существует (node.exe недоступен). Не дёргаем
        // его команду вообще — даже честный Err в логе создавал бы спам
        // «Plugin not found»/лишние запросы. Gateway работает в обоих мирах.
        if (isMobilePlatform() && router !== "gateway") {
          this.cloudRouterCombos[router] = [];
          store.cloudRouterCombos[router] = [];
          continue;
        }
        try {
          const combos = await getCloudRouterCombos(router as any);
          this.cloudRouterCombos[router] = combos;
          store.cloudRouterCombos[router] = combos.map(c => ({ name: c.name, models: c.models || [] }));
        } catch (_) {
          this.cloudRouterCombos[router] = [];
          store.cloudRouterCombos[router] = [];
        }
      }
    } catch (_) {
      this.cloudRouterCombosRequested = false;
      return;
    }
    bus.emit("model-catalog-changed");
  }

  /// Перечитывает комбо КАСТОМНОГО ШЛЮЗА и пишет в store.cloudRouterCombos.
  ///
  /// Дёшево и всегда актуально: плагин отдаёт список шлюза ИЗ КОНФИГА НА
  /// ДИСКЕ, без старта сервера (commands.rs read_combos_from_config), а
  /// дашборд при каждом PATCH видимости моделей пишет диск сразу. Поэтому
  /// вызывается на каждое открытие чат-вкладки и на фокус окна: прежняя
  /// схема — единственная подгрузка при config:loaded (флаг
  /// cloudRouterCombosRequested) + живой мост дашборда (postMessage,
  /// работает только пока настройки открыты) — застревала: правки видимости
  /// из дашборда не доезжали до дропдауна чата (репорт юзера 08.11.26).
  ///
  /// Node-роутер (9router) здесь НЕ перечитывается: его get_combos при
  /// остановленном сервере ПОДНИМАЕТ его (commands.rs:447) — долбить этим
  /// каждое переключение вкладки нельзя; его каталог живёт
  /// по старой схеме (config:loaded + мост).
  private async refreshGatewayCombos() {
    let combos: ComboInfo[];
    try {
      combos = await getCloudRouterCombos("gateway" as any);
    } catch (_) {
      // Шлюз не установлен/недоступен — оставляем последний известный
      // список: молча опустошать его при рестарте шлюза — ложный сигнал
      // «облако пропало»; недоступность выбранной модели честно ловит
      // sendReadiness чата.
      return;
    }
    const next = combos.map(c => ({ name: c.name, models: c.models || [] }));
    const changed =
      JSON.stringify(store.cloudRouterCombos["gateway"] || []) !== JSON.stringify(next);
    store.cloudRouterCombos["gateway"] = next;
    // Перерисовка селектов — только при реальном изменении каталога:
    // чтение с диска при каждом фокусе окна не должно дёргать весь UI.
    if (changed) bus.emit("model-catalog-changed");
  }

  /// Заполняет выпадающий список модели-переводчика из store.models (тот же
  /// каталог, что у основного селекта). Вызов обязателен при загрузке конфига
  /// и при каждом изменении каталога — иначе список остаётся пустым навсегда.
  /// Только локальные модели: translate_message строит локальный LlamaEngine
  /// по пути файла, облачный путь вида "9router:…" он не примет.
  updateTranslatorModelSelect() {
    const sel = this.el.translatorModelSelect;
    if (!sel) return;
    sel.innerHTML = "";
    const placeholder = document.createElement("option");
    placeholder.value = "";
    placeholder.text = "— не выбрано —";
    sel.appendChild(placeholder);
    for (const m of store.models) {
      const o = document.createElement("option");
      o.value = m;
      o.text = m.split(/[/\\]/).pop() || m;
      sel.appendChild(o);
    }
    if (store.translatorModel && store.models.includes(store.translatorModel)) {
      sel.value = store.translatorModel;
    } else {
      sel.value = "";
      // Модель переводчика исчезла из каталога — сбрасываем store, чтобы
      // UI и состояние не разъехались (иначе перевод уйдёт в мёртвый путь).
      store.translatorModel = null;
    }
  }

  private applyTheme(theme: string) {
    const normalized = theme === "light" ? "light" : "dark";
    this.el.themeSelect.value = normalized;
    document.documentElement.setAttribute("data-theme", normalized);
    const key = document.documentElement.dataset.themeCacheKey;
    if (!key) {
      void trackError("settings.theme-cache", new Error("Отсутствует ключ кэша темы"));
      return;
    }
    try {
      localStorage.setItem(key, normalized);
    } catch (e) {
      void trackError("settings.theme-cache", e);
    }
  }

  async loadConfigCore() {
    store.agentsReady = false;
    try {
      const config: any = await invoke("get_config");
      store.models = Array.isArray(config.models) ? config.models : store.models;
      store.lastModel = config.last_model ?? null;
      store.translatorModel = config.translator_model || null;
      if (config.translator_lang) {
        this.el.translatorLangSelect.value = config.translator_lang;
        store.translatorLang = config.translator_lang;
      }
      this.updateTranslatorModelSelect();
      if (config.context_size) store.contextSize = config.context_size;
      if (config.workdir) store.workdir = config.workdir;
      if (config.max_gen_tokens) { this.el.maxGenSlider.value = config.max_gen_tokens.toString(); this.el.maxGenValue.innerText = config.max_gen_tokens.toString(); }
      if (config.chat_font_scale !== undefined) {
        const pct = Math.round(config.chat_font_scale * 100);
        this.el.chatFontSlider.value = pct.toString();
        this.el.chatFontValue.innerText = `${pct}%`;
        this.applyChatFontScale(config.chat_font_scale);
      }
      if (config.theme) this.applyTheme(config.theme);
      if (config.show_advanced_features !== undefined) {
        this.el.chkShowAdvanced.checked = config.show_advanced_features;
        store.showAdvancedFeatures = config.show_advanced_features;
        bus.emit("advanced:visibility", config.show_advanced_features);
      }
      // Единственный источник правды о видимости агентов (в фронтматтере
      // `visible` удалён). Отсутствие ключа = дефолт из бэкенда.
      if (Array.isArray(config.agent_visibility)) {
        store.agentVisibility = config.agent_visibility;
      }
      if (config.allow_error_reports !== undefined) {
        this.el.chkErrorReports.checked = config.allow_error_reports;
        setTelemetryEnabled(config.allow_error_reports);
      }
      // E2: ПК-хост — сохранённый конфиг в инпуты. Отсутствие/пустой base_url =
      // режим выключен; поля остаются пустыми (не показываем «включено» ложно).
      const remoteHost = config.remote_host;
      if (remoteHost && typeof remoteHost.base_url === "string" && remoteHost.base_url.trim()) {
        store.remoteHost = {
          base_url: remoteHost.base_url,
          ...(remoteHost.api_key ? { api_key: remoteHost.api_key } : {}),
        };
        store.remoteHostModel = typeof remoteHost.model === "string" && remoteHost.model.trim()
          ? remoteHost.model
          : null;
        this.el.remoteHostUrl.value = remoteHost.base_url;
        this.el.remoteHostKey.value = remoteHost.api_key || "";
        this.el.remoteHostModel.value = store.remoteHostModel || "";
      } else {
        store.remoteHost = null;
        store.remoteHostModel = null;
      }
      void this.loadDataDir();
      return config;
    } catch (e) {
      showToast(`Ошибка: ${e}`, "error");
      void trackError("settings.loadConfigCore", e);
      return null;
    }
  }

  async hydrateCatalogs(config: any) {
    await Promise.all([
      this.refreshCapabilities(),
      this.loadAgents(config.last_agent),
      this.loadModelParams(),
    ]);
    bus.emit("config:loaded", config);
    void this.ensureCloudRouterCombos();
  }

  async loadConfig() {
    const config = await this.loadConfigCore();
    if (!config) return null;
    await this.hydrateCatalogs(config);
    return config;
  }

  /** Применяет масштаб шрифта чата (1.0 = 100%) через CSS-переменную. */
  private applyChatFontScale(scale: number) {
    document.documentElement.style.setProperty("--chat-font-scale", String(scale));
  }

  // ── Раскладка карточек (сетка 2 колонки / список 1 колонка) ──
  // Тот же приём, что у темы: атрибут на <html> + localStorage, без бэкенда —
  // это чисто видовое предпочтение, не данные пользователя.

  private cardLayoutCacheKey(): string | null {
    return document.documentElement.dataset.cardLayoutCacheKey || null;
  }

  private applyCardLayout(layout: string) {
    const normalized = layout === "list" ? "list" : "grid";
    document.documentElement.dataset.cardLayout = normalized;
    if (this.el.cardLayoutSelect) this.el.cardLayoutSelect.value = normalized;
    return normalized;
  }

  /** Читает сохранённый режим и ставит его до первой отрисовки разделов. */
  private restoreCardLayout() {
    const key = this.cardLayoutCacheKey();
    let saved: string | null = null;
    if (key) {
      try {
        saved = localStorage.getItem(key);
      } catch (e) {
        void trackError("settings.card-layout-cache", e);
      }
    }
    this.applyCardLayout(saved === "list" || saved === "grid" ? saved : "grid");
  }

  private persistCardLayout(layout: string) {
    const key = this.cardLayoutCacheKey();
    if (!key) {
      void trackError("settings.card-layout-cache", new Error("Отсутствует data-card-layout-cache-key"));
      return;
    }
    try {
      localStorage.setItem(key, layout);
    } catch (e) {
      void trackError("settings.card-layout-cache", e);
    }
  }

  private async loadAgents(lastAgent?: string) {
    try {
      const entries: any[] = await invoke("get_agents");
      store.agents = entries;
      // ПУСТОЙ каталог — это НЕ «у пользователя ничего не выбрано», это «ресурсы
      // не доставлены / сканер ничего не нашёл». Резолвить и тем более ПИСАТЬ
      // конфиг по такому каталогу нельзя: 27.11.26 релиз 26.11.13 приехал без
      // ресурсов, `get_agents` вернул [], и миграция записала `agent_visibility: []`
      // — стерев выбор пользователя безвозвратно (вернуть его было нечем, след
      // в конфиге исчез). Пропускаем миграцию целиком: конфиг остаётся нетронутым,
      // а следующий запуск с рабочими ресурсами приведёт его к каталогу.
      if (entries.length === 0) {
        logFront(
          `[settings] каталог агентов пуст — миграция выбора пропущена, ` +
            `конфиг оставлен как есть (${store.agentVisibility.length} id)`,
        );
        store.agentsReady = true;
        bus.emit("model-catalog-changed");
        return;
      }
      // `last_agent` из конфига мог остаться от прошлой версии: агент переименован,
      // переехал в другую папку или удалён. Канонический ID теперь = путь внутри
      // команды, поэтому старый file_stem («shadow_worker») уже ни с чем не совпадёт.
      // Молча оставлять его нельзя: список показал бы пустой выбор, а чат — ошибку
      // «агент не найден». Сбрасываем на «не выбран» и честно пишем в лог.
      let resolved: string | null = lastAgent ?? null;
      if (resolved && !entries.some((e: any) => e.id === resolved)) {
        const migrated = resolveVisibilityAgainstCatalog([resolved], entries);
        if (migrated.resolved.length === 1) {
          // Старый плоский id однозначно соответствует одному агенту — это прообраз
          // миграции, а не догадка. Переписываем конфиг: выбор пользователя не теряется.
          resolved = migrated.resolved[0];
          logFront(
            `[settings] сохранённый агент '${migrated.migrated[0].from}' мигрирован в '${resolved}'`,
          );
          await invoke("set_config_value", { key: "last_agent", value: resolved }).catch(() => {});
        } else {
          logFront(`[settings] сохранённый агент '${resolved}' не найден среди ${entries.length} — выбор сброшен`);
          resolved = null;
          await invoke("set_config_value", { key: "last_agent", value: "" }).catch(() => {});
        }
      }
      store.lastAgent = resolved;

      // Список агентов в чате — та же миграция. До 26.11.2026 конфиг хранил
      // file_stem, и после перехода на канонические ID все записи выглядели
      // «несуществующими»: список пуст, а счётчик показывал длину конфига.
      // Приводим к каталогу и пишем обратно только если что-то реально изменилось.
      const visibility = resolveVisibilityAgainstCatalog(store.agentVisibility, entries);
      if (visibility.migrated.length) {
        logFront(
          `[settings] agent_visibility: мигрировано ${visibility.migrated.length} устаревших id ` +
            `(${visibility.migrated.map(m => `${m.from} → ${m.to}`).join(", ")})`,
        );
      }
      if (visibility.unresolved.length) {
        logFront(
          `[settings] agent_visibility: нет однозначного соответствия для ` +
            `${visibility.unresolved.length} id: ${visibility.unresolved.join(", ")}`,
        );
      }
      // Показываем только найденное, а храним ВЕСЬ список вместе с ненайденными.
      //
      // Store обязан совпадать с конфигом, иначе появляется второй источник правды:
      // `agent-picker.persist()` пишет в конфиг именно `store.agentVisibility`, так
      // что «store = только найденное» означало бы, что первое же действие в
      // Настройках (добавить/убрать/переместить) снова стирает ненайденные id —
      // ровно тот дефект, который чиним. «Что показать» — производное
      // представление (`visibleAgentEntries` фильтрует по каталогу при чтении),
      // а не отдельная копия состояния.
      store.agentVisibility = visibility.preserved;
      if (visibility.migrated.length || visibility.unresolved.length) {
        await invoke("set_config_value", {
          key: "agent_visibility",
          value: visibility.preserved,
        }).catch(() => {});
      }

      store.agentsReady = true;
      bus.emit("model-catalog-changed");
    } catch(e) { void trackError("settings.loadAgents", e); }
  }

  private bindDomEvents() {
    this.el.maxGenSlider?.addEventListener("input", async () => { 
        this.el.maxGenValue.innerText = this.el.maxGenSlider.value; 
        await invoke("set_config_value", { key: "max_gen_tokens", value: parseInt(this.el.maxGenSlider.value, 10) });
    });
    this.el.chatFontSlider?.addEventListener("input", async () => {
        const pct = parseInt(this.el.chatFontSlider.value, 10);
        const scale = pct / 100;
        this.el.chatFontValue.innerText = `${pct}%`;
        this.applyChatFontScale(scale);
        await invoke("set_config_value", { key: "chat_font_scale", value: scale });
    });
    this.el.themeSelect?.addEventListener("change", async () => { this.applyTheme(this.el.themeSelect.value); await invoke("set_theme", { theme: this.el.themeSelect.value }); });
    this.el.cardLayoutSelect?.addEventListener("change", () => {
      const layout = this.applyCardLayout(this.el.cardLayoutSelect.value);
      this.persistCardLayout(layout);
      logFront(`[settings] раскладка карточек: ${layout}`);
    });
    const sliders: [HTMLInputElement, HTMLElement][] = [[this.el.tempSlider, this.el.tempValue],[this.el.topkSlider, this.el.topkValue],[this.el.toppSlider, this.el.toppValue],[this.el.minpSlider, this.el.minpValue],[this.el.reppenSlider, this.el.reppenValue],[this.el.prespenSlider, this.el.prespenValue]];
    for (const [s, l] of sliders) s?.addEventListener("input", () => { l.innerText = s.value; this.saveModelParams(); });
    this.el.btnResetParams?.addEventListener("click", () => { void this.resetDefaults(); });
    this.el.translatorModelSelect?.addEventListener("change", async () => {
      const v = this.el.translatorModelSelect.value || "";
      store.translatorModel = v || null;
      await invoke("set_config_value", { key: "translator_model", value: v });
    });
    this.el.translatorLangSelect?.addEventListener("change", async () => {
      const v = this.el.translatorLangSelect.value;
      store.translatorLang = v;
      await invoke("set_config_value", { key: "translator_lang", value: v });
    });
    this.el.chkShowAdvanced?.addEventListener("change", async () => {
      const val = this.el.chkShowAdvanced.checked;
      store.showAdvancedFeatures = val;
      await invoke("set_config_value", { key: "show_advanced_features", value: val });
      bus.emit("advanced:visibility", val);
    });
    this.el.chkErrorReports?.addEventListener("change", async () => {
      const val = this.el.chkErrorReports.checked;
      // Мгновенно синхронизируем состояние телеметрии и сохраняем настройку.
      setTelemetryEnabled(val);
      await invoke("set_config_value", { key: "allow_error_reports", value: val });
    });
    this.el.btnChangeDataDir?.addEventListener("click", () => { void this.onChangeDataDir(); });
    // E2: ПК-хост. Сохранение — одна запись конфига; пустой адрес = выключение
    // (та же семантика, что null у set_config_value), поэтому отдельная кнопка
    // «Выключить» просто чистит поля и сохраняет null.
    this.el.btnRemoteHostSave?.addEventListener("click", () => { void this.saveRemoteHost(); });
    this.el.btnRemoteHostClear?.addEventListener("click", () => {
      this.el.remoteHostUrl.value = "";
      this.el.remoteHostKey.value = "";
      this.el.remoteHostModel.value = "";
      void this.saveRemoteHost();
    });
  }

  /** E2: сохраняет ПК-хост из полей настроек (или выключает при пустом адресе). */
  private async saveRemoteHost() {
    const baseUrl = this.el.remoteHostUrl.value.trim();
    const apiKey = this.el.remoteHostKey.value.trim();
    const model = this.el.remoteHostModel.value.trim();
    try {
      if (!baseUrl) {
        await invoke("set_config_value", { key: "remote_host", value: null });
        store.remoteHost = null;
        store.remoteHostModel = null;
        showToast("ПК-хост выключен.", "success");
      } else {
        const value: { base_url: string; api_key?: string; model?: string } = { base_url: baseUrl };
        if (apiKey) value.api_key = apiKey;
        if (model) value.model = model;
        await invoke("set_config_value", { key: "remote_host", value });
        store.remoteHost = { base_url: baseUrl, ...(apiKey ? { api_key: apiKey } : {}) };
        store.remoteHostModel = model || null;
        showToast(
          model
            ? `ПК-хост сохранён: ${baseUrl}, модель «${model}».`
            : "ПК-хост сохранён. Укажите модель на ПК, чтобы выбрать её в чате.",
          "success",
        );
      }
      bus.emit("model-catalog-changed");
    } catch (e) {
      showToast(`Не удалось сохранить ПК-хост: ${e}`, "error");
      void trackError("settings.saveRemoteHost", e);
    }
  }

  /** Загружает текущий путь общего хранилища (`KingOrchData`) в плашку. */
  private async loadDataDir() {
    try {
      const dir = await invoke<string>("get_data_dir");
      this.el.dataDirDisplay.textContent = dir || "не выбрано";
    } catch (e) {
      this.el.dataDirDisplay.textContent = "ошибка загрузки";
      void trackError("settings.loadDataDir", e);
    }
  }

  /** Диалог выбора папки → set_data_dir → обновление плашки. */
  private async onChangeDataDir() {
    try {
      const sel = await openDialog({ directory: true });
      if (!sel) return;
      const path = Array.isArray(sel) ? sel[0] : sel;
      if (!path) return;
      const saved = await invoke<string>("set_data_dir", { path });
      this.el.dataDirDisplay.textContent = saved;
      showToast("Путь хранилища изменён. Движки обновят его после переоткрытия вкладки «Движки».", "success");
      bus.emit("model-catalog-changed");
      window.dispatchEvent(new CustomEvent("cloud-routers:combos-changed"));
    } catch (e) {
      showToast(`Ошибка смены пути: ${e}`, "error");
      void trackError("settings.onChangeDataDir", e);
    }
  }

  private bindBusEvents() {
    // Параметры сэмплинга = АКТИВНАЯ вкладка (селекты моделей per-tab):
    // меняется выбор в активной вкладке → перечитываем параметры.
    bus.on("model:changed", (modelPath: string) => {
      if (getActiveChatController()?.modelSelectValue === modelPath) this.loadModelParams();
    });
    // Каталог моделей изменился (добавили/удалили модель) — перерисовываем и
    // селект переводчика, как это делают чат-вкладки.
    bus.on("model-catalog-changed", () => this.updateTranslatorModelSelect());
    // Открытие чат-вкладки / возврат фокуса в окно — момент, когда список
    // моделей реально нужен: перечитываем каталог кастомного шлюза ИЗ КОНФИГА
    // НА ДИСКЕ (дёшево: read_combos_from_config, без старта сервера; PATCH
    // видимости из дашборда пишет диск сразу). Живой мост дашборда
    // (postMessage) работает только пока настройки открыты — без этого
    // правки видимости из дашборда не доезжали до дропдауна чата
    // (репорт юзера 08.11.26). Node-роутеры не трогаем: их get_combos
    // при остановленном сервере ПОДНИМАЕТ его (commands.rs:447).
    bus.on("tab:activated", (tab: { type?: string }) => {
      if (tab?.type === "chat" || tab?.type === "main") void this.refreshGatewayCombos();
    });
    window.addEventListener("focus", () => void this.refreshGatewayCombos());
  }
}