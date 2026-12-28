/**
 * Тонкий бутстраппер — только создаёт контроллеры и связывает их.
 * Вся логика изолирована в модулях-контроллерах.
 * Импорты идут через двери (index.ts) — модули не лезут в кишки друг друга.
 */
import { initConfirmDialog, initImageViewer, initSchemeRegistry, initPermissionDialog, showToast, initMobileAppBar } from "./ui";
// Регистрирует Web Component <about-updates-panel>, <logs-panel> и <llama-*-panel> из переиспользуемых плагинов.
import "@my-tauri-plugins/plugin-about-updates";
import "@my-tauri-plugins/plugin-logs";
import "@my-tauri-plugins/plugin-llama-engine";
// Регистрирует <image-engine-panel> / <image-bundle-panel> (движок изображений + бандл Qwen Image 2.1).
import "@my-tauri-plugins/plugin-image-engine";
// Регистрирует <mesh-engine-panel> (движок 3D-генерации trellis.cpp: установка + выбор папки).
import "@my-tauri-plugins/plugin-mesh-engine";
// Регистрирует <cloud-routers-panel> (облачный шлюз Gateway).
import "@my-tauri-plugins/plugin-cloud-routers";
// Регистрирует <proxy-channels-panel> (каналы Hydra: общий демон с ProxyHydra).
import "@my-tauri-plugins/plugin-proxy-channels";
// Регистрирует <downloader-widget> / <downloader-progress> (единый прогресс загрузок).
import "@my-tauri-plugins/plugin-downloader";
import { initUpdateWatcher as initLlamaUpdateWatcher } from "@my-tauri-plugins/plugin-llama-engine";
import { initUpdateWatcher as initImageUpdateWatcher } from "@my-tauri-plugins/plugin-image-engine";
import { initMeshUpdateWatcher } from "@my-tauri-plugins/plugin-mesh-engine";
import { initUpdateWatcher as initRoutersUpdateWatcher, onOpenDashboard, onStatusChange } from "@my-tauri-plugins/plugin-cloud-routers";
import {
  SessionController, SettingsController, AgentPickerController,
  UpdatePopupController, TabController, initChatEventRouter,
  loadGraphController, initUpdateBadgeTargets, initUpdateWatchers, getTabNavigationMenu,
  initCardLayout, createAgentStudioTab, ProfileTransferController,
} from "./controllers";
import type { SharedChatControls } from "./utils";
import type { TabSection } from "./types";
import { logFront } from "@my-tauri-plugins/plugin-logs";
import { initTelemetry, trackError } from "./telemetry";
import { loadMachineCapabilities, initPlatformMarker } from "./services";
import { store } from "./store";
import { bus } from "./events";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const bootStartedAt = performance.now();

function revealBootScreen() {
  requestAnimationFrame(() => {
    document.getElementById("boot-screen")?.classList.add("is-hidden");
    logFront(`[BOOT] first UI frame ${Math.round(performance.now() - bootStartedAt)}ms`);
  });
}

async function initApp() {
  logFront(`[BOOT] initApp start ${Math.round(performance.now() - bootStartedAt)}ms`);
  // ─── Детект перезагрузки рендерера (01.11.26) ───
  // WebView2 при исчерпании памяти умирает на краш-странице «На этой странице
  // возникла проблема»; клик «Обновить» перезапускает ПРИЛОЖЕНИЕ целиком с
  // нуля, и раньше это никак не отражалось в логе — краш был невидим.
  // Счётчик загрузок живёт в sessionStorage (переживает перезагрузку
  // рендерера, умирает вместе с окном приложения) — как только он превышает 1,
  // это перезагрузка после краша/обновления страницы, пишем явную строку в лог.
  try {
    const BOOT_SEQ_KEY = "ko_boot_seq";
    const prev = Number(sessionStorage.getItem(BOOT_SEQ_KEY) || "0");
    const seq = prev + 1;
    sessionStorage.setItem(BOOT_SEQ_KEY, String(seq));
    if (seq > 1) {
      logFront(`[FE] [BOOT] интерфейс перезагружен после краша/обновления рендерера (перезагрузка #${seq - 1})`);
    }
  } catch {
    /* sessionStorage недоступен — детект не критичен */
  }
  // ─── Телеметрия: вешаем ловушки ошибок UI раньше всего остального ───
  // (уважает настройку «Отправлять анонимные отчёты об ошибках»)
  await initTelemetry();
  // Маркер платформы — compile-time факт через get_platform (НЕ зависит от
  // реестра возможностей), ДО первого рендера: CSS и скрытие desktop-only
  // опираются на body.platform-mobile.
  await initPlatformMarker();
  // Снимок возможностей машины (B4): get_capabilities ждёт готовности реестра
  // (async, ReadySignal) — селекты моделей/панели читают вердикты из него.
  await loadMachineCapabilities();
  initConfirmDialog();
  initImageViewer();
  // Регистрация фенс-типов схем (КЕЙС психотерапевта и др.) ДО первого
  // renderMarkdown: без неё pre.scheme-fence не создаётся и карточки схем
  // не появляются в чате (регресс 09.11.26).
  initSchemeRegistry();
  initPermissionDialog();
  // Плотная упаковка карточек в разделах (Настройки/Движки/тесты).
  // До старта сетки работают в запасном режиме — разметка не зависит от JS.
  initCardLayout();

  // ─── Глобальные Tauri-события движка и агентов (регистрируются ОДИН раз) ───
  // (прогресс/статус/стриминг маршрутизируются в обрабатывающую чат-вкладку)
  initChatEventRouter();

  // ─── Сторожевик зависаний главного потока ───
  // Если поток UI заблокирован дольше ~1с (тяжёлый рендер/синх. работа),
  // пишем в локальный лог — помогает диагностировать «белые» окна и фризы.
  try {
    if ("PerformanceObserver" in window) {
      const po = new PerformanceObserver((list) => {
        for (const entry of list.getEntries()) {
          const blocked = Math.round(entry.duration);
          if (blocked >= 1000) {
            logFront(`[FE-STALL] main thread blocked ${blocked}ms (${entry.name})`);
          }
        }
      });
      po.observe({ entryTypes: ["longtask"] });
    }
  } catch {
    /* PerformanceObserver недоступен — не критично */
  }

  // ─── Общие (статичные) контролы сэмплинга: живут в разделе «Настройки»,
  // используются ВСЕМИ чат-вкладками. ───
  const sharedSampling: SharedChatControls = {
    maxGenSlider: $<HTMLInputElement>("max-gen-slider"),
    tempSlider: $<HTMLInputElement>("temp-slider"),
    topkSlider: $<HTMLInputElement>("topk-slider"),
    toppSlider: $<HTMLInputElement>("topp-slider"),
    minpSlider: $<HTMLInputElement>("minp-slider"),
    reppenSlider: $<HTMLInputElement>("reppen-slider"),
    prespenSlider: $<HTMLInputElement>("prespen-slider"),
  };

  // ─── Контроллер раздела «История сессий» ───
  // Экземпляр живёт всё приложение: слушает bus (session:open/session:deleted),
  // по которым TabController открывает/закрывает вкладки.
  const sessionCtrl = new SessionController({
    sessionList: $<HTMLDivElement>("session-list"),
    sessionPreviewTitle: $<HTMLDivElement>("session-preview-title"),
    sessionPreviewDate: $<HTMLDivElement>("session-preview-date"),
    sessionPreviewId: $<HTMLDivElement>("session-preview-id"),
    sessionPreviewOpen: $<HTMLButtonElement>("session-preview-open"),
    sessionPreviewMenu: $<HTMLButtonElement>("session-preview-menu"),
    sessionPreviewMenuDropdown: $<HTMLDivElement>("session-preview-dropdown"),
    sessionPreviewBody: $<HTMLDivElement>("session-preview-body"),
    sessionSelectToggle: $<HTMLButtonElement>("session-select-toggle"),
    sessionSelectBar: $<HTMLDivElement>("session-select-bar"),
    sessionSelectCount: $<HTMLSpanElement>("session-select-count"),
    sessionSelectAll: $<HTMLButtonElement>("session-select-all"),
    sessionBulkDelete: $<HTMLButtonElement>("session-bulk-delete"),
    sessionSelectCancel: $<HTMLButtonElement>("session-select-cancel"),
  });

  // ─── Контроллер настроек (раздел ⚙️; селекты моделей/агентов — per-tab) ───
  const settingsCtrl = new SettingsController({
    maxGenSlider: $<HTMLInputElement>("max-gen-slider"), maxGenValue: $<HTMLElement>("max-gen-value"),
    chatFontSlider: $<HTMLInputElement>("chat-font-slider"), chatFontValue: $<HTMLElement>("chat-font-value"),
    themeSelect: $<HTMLSelectElement>("theme-select"),
    cardLayoutSelect: $<HTMLSelectElement>("card-layout-select"),
    tempSlider: $<HTMLInputElement>("temp-slider"), tempValue: $<HTMLElement>("temp-value"),
    topkSlider: $<HTMLInputElement>("topk-slider"), topkValue: $<HTMLElement>("topk-value"),
    toppSlider: $<HTMLInputElement>("topp-slider"), toppValue: $<HTMLElement>("topp-value"),
    minpSlider: $<HTMLInputElement>("minp-slider"), minpValue: $<HTMLElement>("minp-value"),
    reppenSlider: $<HTMLInputElement>("reppen-slider"), reppenValue: $<HTMLElement>("reppen-value"),
    prespenSlider: $<HTMLInputElement>("prespen-slider"), prespenValue: $<HTMLElement>("prespen-value"),
    btnResetParams: $<HTMLButtonElement>("btn-reset-params"),
    chkShowAdvanced: $<HTMLInputElement>("chk-show-advanced"),
    chkErrorReports: $<HTMLInputElement>("chk-error-reports"),
    translatorModelSelect: $<HTMLSelectElement>("translator-model-select"),
    translatorLangSelect: $<HTMLSelectElement>("translator-lang-select"),
    dataDirDisplay: $<HTMLElement>("data-dir-display"),
    btnChangeDataDir: $<HTMLButtonElement>("btn-change-data-dir"),
  });

  // ─── Перенос настроек между устройствами (T1) ───
  // QR-выдача, импорт по ссылке и файловый фоллбэк. Вся бизнес-логика слива
  // живёт в Rust (`api/profile_transfer.rs`) — контроллер только UI.
  // `scanQr` — кнопка камеры: контроллер сам решает, показывать ли её
  // (только мобила; платформа уже определена выше initPlatformMarker).
  new ProfileTransferController({
    showQr: $<HTMLButtonElement>("btn-profile-show-qr"),
    cancel: $<HTMLButtonElement>("btn-profile-cancel"),
    qrArea: $<HTMLElement>("profile-qr-area"),
    qrSvg: $<HTMLElement>("profile-qr-svg"),
    qrPin: $<HTMLElement>("profile-qr-pin"),
    qrPort: $<HTMLElement>("profile-qr-port"),
    qrTtl: $<HTMLElement>("profile-qr-ttl"),
    qrUri: $<HTMLTextAreaElement>("profile-qr-uri"),
    importUri: $<HTMLTextAreaElement>("profile-import-uri"),
    importUriBtn: $<HTMLButtonElement>("btn-profile-import-uri"),
    scanQr: $<HTMLButtonElement>("btn-profile-scan-qr"),
    filePassword: $<HTMLInputElement>("profile-file-password"),
    exportFileBtn: $<HTMLButtonElement>("btn-profile-export-file"),
    importFileBtn: $<HTMLButtonElement>("btn-profile-import-file"),
    status: $<HTMLElement>("profile-transfer-status"),
  });

  // ─── Панель «Агенты в чате» (две колонки в Настройках) ───
  // Контроллер сам подписан на `model-catalog-changed`, поэтому перерисовывается
  // и после загрузки конфига, и после правки выбора — держим только в шине.
  new AgentPickerController({
    root: $<HTMLElement>("group-box-chat-agents"),
    selectedTitle: $<HTMLElement>("agent-picker-selected-title"),
    selectedList: $<HTMLUListElement>("agent-picker-selected-list"),
    selectedEmpty: $<HTMLElement>("agent-picker-selected-empty"),
    selectedStale: $<HTMLElement>("agent-picker-selected-stale"),
    clearBtn: $<HTMLButtonElement>("agent-picker-clear"),
    search: $<HTMLInputElement>("agent-picker-search"),
    addGraphsBtn: $<HTMLButtonElement>("agent-picker-add-graphs"),
    addAgentsBtn: $<HTMLButtonElement>("agent-picker-add-agents"),
    resetBtn: $<HTMLButtonElement>("agent-picker-reset"),
    catalogGroups: $<HTMLElement>("agent-picker-catalog-groups"),
    catalogEmpty: $<HTMLElement>("agent-picker-catalog-empty"),
  });

  // ─── Вкладки рабочей области (браузерные вкладки) ───
  // Студия агентов здесь НЕ создаётся: её экземпляр принадлежит вкладке и рождается
  // в момент открытия раздела. `TabController` получает только фабрику — знание
  // «как собрать студию» живёт в `controllers/studio-page`, а не в бутстраппере.
  // Иначе получилось бы ровно то, от чего уходили: один глобальный экземпляр на
  // приложение, который вторая вкладка делит с первой.
  const tabCtrl = new TabController(
    $<HTMLElement>("workspace-tabs"),
    $<HTMLElement>("workspace-tab-actions"),
    $<HTMLElement>("chat-tab-slot"),
    sharedSampling,
    {
      createStudioTab: (instanceKey) => createAgentStudioTab(instanceKey, loadGraphController),
      onSectionActivated: (_tab, section) => {
        if (section === "sessions") {
          void sessionCtrl.loadSessionsListUI();
        }
      },
    },
  );

  const config = await settingsCtrl.loadConfigCore();
  tabCtrl.init(config ?? {}, false);

  // M4: мобильная шапка подключается ПОСЛЕ создания TabController —
  // «Новый чат»/«Настройки» идут через уже существующий контроллер, без
  // дублирования состояния. На desktop модуль сразу возвращается.
  const mobileBar = initMobileAppBar({
    settingsOpener: () => { tabCtrl.openSectionInPlace("settings"); },
    restoreChat: () => {
      const candidate = store.tabs.find(t => t.type === "chat" || t.type === "main");
      if (candidate) tabCtrl.activate(candidate.id);
    },
    newChat: () => { tabCtrl.newMainTab(); },
    // ⋮-меню сессий в мобильном drawer: владелец действий — SessionController
    // (SSOT runSessionAction), mobile-appbar только рендерит и зовёт.
    sessionAction: (action, id, title) => { void sessionCtrl.runSessionAction(action, id, title); },
  });

  revealBootScreen();
  if (config) void settingsCtrl.hydrateCatalogs(config);
  logFront(`[BOOT] first UI ready ${Math.round(performance.now() - bootStartedAt)}ms`);

  // Кнопка ⚙ рядом со списком агентов в чате: открываем раздел Настроек и
  // подсвечиваем панель, чтобы юзер не искал её глазами.
  bus.on("agents:pick-requested", () => {
    tabCtrl.openSectionInPlace("settings");
    const box = $<HTMLElement>("group-box-chat-agents");
    if (!box) return;
    box.scrollIntoView({ behavior: "smooth", block: "center" });
    box.classList.add("is-highlighted");
    window.setTimeout(() => box.classList.remove("is-highlighted"), 1600);
  });

  // ——— Быстрая навигация по разделам (открытие в той же вкладке) ———
  // Делегирование на document: клоны settings/engines (дубли вкладок) id не
  // несут, слушатель на одном #settings-nav их бы не поймал.
  document.addEventListener("click", (e) => {
    const btn = (e.target as HTMLElement).closest(".settings-nav-btn") as HTMLElement | null;
    if (!btn) return;
    const section = btn.dataset.section as TabSection | undefined;
    if (!section) return;
    tabCtrl.openSectionInPlace(section);
  });

  // ─── Синхронизация списка моделей после изменений в веб-компонентах плагина ───
  // Модели добавляются/удаляются/скачиваются в <llama-*-panel>; обновляем
  // общие каталоги в Store (chat-вкладки перерисовывают селекты по config:loaded).
  document.addEventListener("llama:models-changed", () => {
    void settingsCtrl.loadConfig();
  });

  // ─── Проверка обновления при старте (всплывающее окно справа по центру) ───
  const updatePopupCtrl = new UpdatePopupController({
    container: $<HTMLElement>("update-popup"),
    btnUpdate: $<HTMLButtonElement>("btn-update-now"),
    btnLater: $<HTMLButtonElement>("btn-update-later"),
  });
  void updatePopupCtrl.checkOnStartup();

  // ─── Бейджи обновлений на кнопках меню и настройках ───
  const navMenu = getTabNavigationMenu(tabCtrl);
  initUpdateBadgeTargets({ menuEngines: navMenu });
  initLlamaUpdateWatcher();
  initImageUpdateWatcher();
  initMeshUpdateWatcher();
  initRoutersUpdateWatcher();
  initUpdateWatchers();

  // ─── Дашборд роутера открываем вкладкой внутри приложения ───
  // Плагин поднимает роутер и присылает готовое событие с адресом; хост только
  // показывает вкладку. Отдельный пункт меню для этого не нужен — единственная
  // точка входа «Web UI» живёт в панели плагина.
  void onOpenDashboard((p) => {
    logFront(`[dash] open_dashboard: router=${p.router} base_url=${p.base_url}`);
    try {
      // Кнопка Web UI живёт в панели Настроек; на mobile это полноэкранный слой,
      // который CSS-правилом прячет #chat-tab-slot. Закрываем слой БЕЗ
      // restoreChat (он вернёт в чат и перезатрёт активную webview-вкладку):
      // дальше openWebview сам активирует созданную вкладку (CDP 29.11.26:
      // slot display:none → iframe 0×0 и чёрный экран без ошибок).
      mobileBar?.closeSettingsOverlay();
      const tab = tabCtrl.openWebview(p);
      logFront(`[dash] вкладка ${tab.id} → ${tab.url}`);
    } catch (e) {
      showToast(`Не удалось открыть Web UI роутера: ${e}`, "error");
      void trackError("tabs.openWebview", e);
    }
  }).catch((e) => void trackError("tabs.openWebview-listen", e));

  // События жизни шлюза от супервизора плагина: при `running:true` (порт уже
  // проверен пробой) перезагружаем вкладки дашборда этого адреса — застрявшие
  // на странице ошибки «отказано в подключении» оживают без ручного закрытия
  // (инцидент 25.10.26). `running:false` таб не трогает: ошибка внутри iframe
  // видна сама, плюс дашборд показывает свой офлайн-баннер.
  void onStatusChange((p) => {
    if (!p.running) return;
    try {
      tabCtrl.reloadWebviewsByBaseUrl(p.base_url);
    } catch (e) {
      void trackError("tabs.reloadWebviewsByBaseUrl", e);
    }
  }).catch((e) => void trackError("tabs.reloadWebviewsByBaseUrl-listen", e));
}

document.addEventListener("DOMContentLoaded", () => {
  initApp().catch((e) => {
    revealBootScreen();
    console.error("initApp failed:", e);
    showToast(`Ошибка инициализации: ${e}`, "error");
    void trackError("init", e);
  });
});