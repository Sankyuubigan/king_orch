/**
 * Мобильная шапка и её «листы» (PRP 261128_0153, M4).
 *
 * Только mobile: модуль не создаёт DOM, пока `body.platform-mobile` не выставлен
 * бутстраппером. Вся логика работает через уже существующие контроллеры/шину —
 * нового состояния и дублей селектов нет.
 */

import { bus } from "../events";
import { fetchSessions } from "../services";

type SettingsOpener = () => void;
type ChatRestorer = () => void;

interface MobileAppBarDeps {
  settingsOpener: SettingsOpener;
  restoreChat: ChatRestorer;
  newChat: () => void;
}

interface ChatControls {
  agentSelect?: HTMLSelectElement;
  modelSelect?: HTMLSelectElement;
  strategyToggle?: HTMLInputElement;
  tokenCounter?: HTMLElement;
}

export interface MobileAppBarHandle {
  /** Закрыть полноэкранный слой Настроек, НЕ переключая активную вкладку.
   *  Нужно, когда из Настроек открывается другая вкладка (Web UI дашборда):
   *  `body.mobile-settings-open` прячет #chat-tab-slot, и новая вкладка
   *  остаётся 0×0 (доказано через CDP 29.11.26). */
  closeSettingsOverlay: () => void;
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  return node;
}

function currentChatControls(): ChatControls | null {
  const page = document.querySelector<HTMLElement>("#chat-tab-slot .tab-page.active");
  if (!page) return null;
  return {
    agentSelect: page.querySelector<HTMLSelectElement>("select.agent-select") ?? undefined,
    modelSelect: page.querySelector<HTMLSelectElement>("select.model-select") ?? undefined,
    strategyToggle: page.querySelector<HTMLInputElement>("input.strategy-switch") ?? undefined,
    tokenCounter: page.querySelector<HTMLElement>(".token-counter") ?? undefined,
  };
}

function selectedLabel(select: HTMLSelectElement | undefined): string {
  if (!select) return "—";
  const option = select.selectedOptions[0];
  const raw = option?.textContent?.trim() || select.value || "—";
  // В селектах модели хранят полные пути/префиксы — в шапке показываем
  // только последний сегмент, чтобы строка не ломалась на 360px.
  return raw.split(/[\\/]/).pop()?.trim() || raw;
}

export function initMobileAppBar(deps: MobileAppBarDeps): MobileAppBarHandle | null {
  if (!document.body.classList.contains("platform-mobile")) return null;

  const bar = el("header", "mobile-appbar");
  bar.setAttribute("aria-label", "Мобильная панель");

  const menu = el("button", "mobile-appbar-btn");
  menu.type = "button";
  menu.textContent = "☰";
  menu.title = "Сессии";
  menu.setAttribute("aria-label", "Сессии");

  const pill = el("button", "mobile-appbar-pill");
  pill.type = "button";
  pill.setAttribute("aria-label", "Агент и модель");

  const add = el("button", "mobile-appbar-btn");
  add.type = "button";
  add.textContent = "+";
  add.title = "Новый чат";
  add.setAttribute("aria-label", "Новый чат");

  const settings = el("button", "mobile-appbar-btn");
  settings.type = "button";
  settings.textContent = "⚙️";
  settings.title = "Настройки";
  settings.setAttribute("aria-label", "Настройки");

  bar.append(menu, pill, add, settings);
  document.querySelector(".app-container")?.prepend(bar);

  // ── Drawer сессий ──
  const backdrop = el("div", "mobile-overlay-backdrop");
  backdrop.hidden = true;
  const drawer = el("aside", "mobile-drawer");
  drawer.setAttribute("aria-label", "История чатов");
  drawer.hidden = true;
  const drawerTitle = el("div", "mobile-sheet-title");
  drawerTitle.textContent = "История чатов";
  const sessionList = el("div", "mobile-session-list");
  const drawerClose = el("button", "mobile-sheet-close");
  drawerClose.type = "button";
  drawerClose.textContent = "✕";
  drawerClose.setAttribute("aria-label", "Закрыть");
  drawer.append(drawerTitle, drawerClose, sessionList);
  document.body.append(backdrop, drawer);

  // ── Bottom Sheet ──
  const sheet = el("section", "mobile-bottom-sheet");
  sheet.setAttribute("aria-label", "Выбор агента и модели");
  sheet.hidden = true;
  const sheetTitle = el("div", "mobile-sheet-title");
  sheetTitle.textContent = "Агент и модель";
  const sheetClose = el("button", "mobile-sheet-close");
  sheetClose.type = "button";
  sheetClose.textContent = "✕";
  sheetClose.setAttribute("aria-label", "Закрыть");
  const sheetBody = el("div", "mobile-sheet-body");
  sheet.append(sheetTitle, sheetClose, sheetBody);
  document.body.append(sheet);

  const closeOverlays = (): boolean => {
    if (sheet.hidden && drawer.hidden) return false;
    sheet.hidden = true;
    drawer.hidden = true;
    backdrop.hidden = true;
    return true;
  };

  // ── Системный Back: слой закрывается, приложение остаётся (M7) ──
  // Android-WebView обрабатывает Back через `canGoBack()/goBack()` в
  // WryActivity, а НЕ через keydown: пока история пуста, `canGoBack()` = false
  // и Tauri завершает Activity — приложение уходит в фон, хотя на экране
  // открыт Bottom Sheet. Поэтому каждый открытый слой кладёт запись в
  // history; Back снимает её → `popstate` → слой закрывается. Когда записей
  // нет, поведение прежнее (сворачивание) — но это уже осознанный Back на
  // пустом экране, а не на открытом листе.
  let layerPushed = false;

  const pushLayerEntry = (): void => {
    if (layerPushed) return;
    try {
      history.pushState({ kyLayer: true }, "");
      layerPushed = true;
    } catch {
      // history недоступен (нестандартный WebView) — слой просто закроется
      // кнопкой; Back в этом случае ведёт себя как раньше.
    }
  };

  const popLayerEntry = (): void => {
    if (!layerPushed) return;
    layerPushed = false;
    try {
      history.back();
    } catch {
      /* запись уже снята — закрывать нечего */
    }
  };

  const closeOverlaysByUser = (): void => {
    if (closeOverlays()) popLayerEntry();
  };

  window.addEventListener("popstate", () => {
    if (!layerPushed) return;
    layerPushed = false;
    // M7 (инцидент 02.12.26, доказано скриншотом на MuMu): Настройки на mobile —
    // это НЕ отдельная вкладка, а класс `mobile-settings-open` на body поверх
    // вкладки, которую активировал `openSectionInPlace("settings")`. Снятие
    // только класса (restore=false) возвращало appbar чата, но `#view-settings`
    // оставался `.active` → на экране оставались Настройки с шапкой чата.
    // Поэтому при Back из слоя Настроек обязателен возврат в чат; для
    // drawer/sheet restore не нужен и вреден (перетёр бы активную webview-вкладку).
    const settingsWasOpen = document.body.classList.contains("mobile-settings-open");
    closeOverlays();
    closeSettings(settingsWasOpen);
  });

  const openBackdrop = () => {
    backdrop.hidden = false;
  };

  menu.addEventListener("click", () => {
    if (!drawer.hidden) {
      closeOverlaysByUser();
      return;
    }
    closeOverlays();
    openBackdrop();
    drawer.hidden = false;
    pushLayerEntry();
    void renderSessions();
  });

  pill.addEventListener("click", () => {
    if (!sheet.hidden) {
      closeOverlaysByUser();
      return;
    }
    closeOverlays();
    openBackdrop();
    sheet.hidden = false;
    pushLayerEntry();
    renderSheet();
  });

  add.addEventListener("click", () => {
    closeOverlaysByUser();
    deps.newChat();
  });

  // Настройки на mobile — полноэкранный слой поверх чата, а не вкладка (M4).
  // DOM #view-settings НЕ переносим: им управляет TabController, а класс на body
  // заставляет тот же узел занять весь экран с собственной шапкой «← Назад».
  const settingsView = document.querySelector<HTMLElement>("#view-settings");
  const settingsBack = el("button", "mobile-settings-back");
  settingsBack.type = "button";
  settingsBack.textContent = "← Назад Настройки";
  if (settingsView) settingsView.prepend(settingsBack);

  const openSettings = () => {
    closeOverlays();
    deps.settingsOpener();
    document.body.classList.add("mobile-settings-open");
    settingsView?.classList.add("mobile-settings-active");
    pushLayerEntry();
  };
  const closeSettings = (restore = true) => {
    document.body.classList.remove("mobile-settings-open");
    settingsView?.classList.remove("mobile-settings-active");
    if (restore) deps.restoreChat();
  };
  const closeSettingsOverlay = () => {
    closeSettings(false);
    popLayerEntry();
  };

  const closeSettingsByUser = () => {
    closeSettings();
    popLayerEntry();
  };

  settings.addEventListener("click", openSettings);
  settingsBack.addEventListener("click", closeSettingsByUser);

  backdrop.addEventListener("click", closeOverlaysByUser);
  drawerClose.addEventListener("click", closeOverlaysByUser);
  sheetClose.addEventListener("click", closeOverlaysByUser);

  // Аппаратная клавиатура/эмулятор: Escape и Backspace закрывают верхний слой.
  // На телефоне системный Back идёт другим путём (WryActivity → history),
  // см. блок popstate выше — эти два механизма не конфликтуют: keydown
  // срабатывает только при реальном нажатии клавиши.
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" && event.key !== "Backspace") return;
    if (document.body.classList.contains("mobile-settings-open")) {
      closeSettingsByUser();
      event.preventDefault();
      return;
    }
    if (closeOverlays()) {
      popLayerEntry();
      event.preventDefault();
    }
  });

  function updatePill(): void {
    const c = currentChatControls();
    const agent = selectedLabel(c?.agentSelect);
    const model = selectedLabel(c?.modelSelect);
    // Две строки, у каждой свой ellipsis (styles.css): полное имя агента
    // с путём графа больше не выталкивает модель за край плашки.
    pill.textContent = "";
    const agentLine = el("span", "mobile-appbar-pill__agent");
    agentLine.textContent = `🤖 ${agent}`;
    const modelLine = el("span", "mobile-appbar-pill__model");
    modelLine.textContent = `${model} ▾`;
    pill.append(agentLine, modelLine);
    pill.title = `${agent} · ${model}`;
  }

  function renderSheet(): void {
    sheetBody.innerHTML = "";
    const c = currentChatControls() ?? {};

    const makeRow = (label: string, control: HTMLElement): void => {
      const row = el("div", "mobile-sheet-row");
      const title = el("div", "mobile-sheet-row-title");
      title.textContent = label;
      row.append(title, control);
      sheetBody.appendChild(row);
    };

    if (c.agentSelect) {
      const clone = c.agentSelect.cloneNode(true) as HTMLSelectElement;
      clone.className = "mobile-sheet-select";
      clone.value = c.agentSelect.value;
      clone.addEventListener("change", () => {
        c.agentSelect!.value = clone.value;
        c.agentSelect!.dispatchEvent(new Event("change", { bubbles: true }));
        updatePill();
      });
      makeRow("Агент", clone);
    }
    if (c.modelSelect) {
      const clone = c.modelSelect.cloneNode(true) as HTMLSelectElement;
      clone.className = "mobile-sheet-select";
      clone.value = c.modelSelect.value;
      clone.addEventListener("change", () => {
        c.modelSelect!.value = clone.value;
        c.modelSelect!.dispatchEvent(new Event("change", { bubbles: true }));
        updatePill();
      });
      makeRow("Модель", clone);
    }
    if (c.strategyToggle) {
      const label = el("label", "mobile-sheet-row");
      const title = el("span", "mobile-sheet-row-title");
      title.textContent = "Fused Mode";
      const toggle = el("input", "mobile-sheet-toggle");
      toggle.type = "checkbox";
      toggle.checked = c.strategyToggle.checked;
      toggle.disabled = c.strategyToggle.disabled;
      toggle.addEventListener("change", () => {
        c.strategyToggle!.checked = toggle.checked;
        c.strategyToggle!.dispatchEvent(new Event("change", { bubbles: true }));
      });
      label.append(title, toggle);
      sheetBody.appendChild(label);
    }
    const context = el("div", "mobile-sheet-row");
    const title = el("span", "mobile-sheet-row-title");
    title.textContent = "Контекст";
    const value = el("strong", "mobile-sheet-context");
    value.textContent = c.tokenCounter?.textContent?.trim() || "— / …";
    context.append(title, value);
    sheetBody.appendChild(context);
    updatePill();
  }

  async function renderSessions(): Promise<void> {
    sessionList.innerHTML = "";
    const loading = el("div", "mobile-sheet-hint");
    loading.textContent = "Загрузка…";
    sessionList.appendChild(loading);
    try {
      const sessions = await fetchSessions();
      sessionList.innerHTML = "";
      if (!sessions.length) {
        const empty = el("div", "mobile-sheet-hint");
        empty.textContent = "История чатов пуста";
        sessionList.appendChild(empty);
        return;
      }
      for (const s of sessions) {
        const item = el("button", "mobile-session-item");
        item.type = "button";
        const title = typeof s.title === "string" && s.title.trim()
          ? s.title.trim()
          : "Без названия";
        item.textContent = title;
        item.addEventListener("click", () => {
          closeOverlays();
          bus.emit("session:open", s.id);
        });
        sessionList.appendChild(item);
      }
    } catch (error) {
      sessionList.innerHTML = "";
      const hint = el("div", "mobile-sheet-hint");
      hint.textContent = `Не удалось загрузить сессии: ${error}`;
      sessionList.appendChild(hint);
    }
  }

  // Пилюля и счётчик обновляются вместе с каталогом/активной вкладкой.
  bus.on("model-catalog-changed", updatePill);
  bus.on("model:changed", updatePill);
  bus.on("tab:activated", () => {
    // Инстанс мог быть заменён другим initMobileAppBar() в тестах/горячей
    // перезагрузке: старые обработчики на глобальной шине должны молчать,
    // иначе они будут снимать overlay чужого DOM.
    if (!bar.isConnected) return;
    closeOverlays();
    // Полноэкранный слой Настроек (mobile-settings-open) CSS-правилом прячет
    // #chat-tab-slot и все .view, кроме #view-settings. Любой переход на
    // вкладку/секцию, которая НЕ является самой страницей Настроек, обязан
    // снять слой без restoreChat(): restoreChat() вернул бы в чат и перезатрёт
    // только что активированную вкладку (Web UI, Логи, Сессии…). tabs.ts в
    // activate() ставит .active на целевую view ДО emit tab:activated, поэтому
    // отсутствие .active на #view-settings — надёжный сигнал «ушли из настроек».
    if (
      document.body.classList.contains("mobile-settings-open") &&
      !settingsView?.classList.contains("active")
    ) {
      closeSettings(false);
      // Вместе со слоем снимаем и его запись истории: иначе следующий
      // системный Back потратился бы на «пустой» возврат.
      popLayerEntry();
    }
    updatePill();
  });

  updatePill();
  return { closeSettingsOverlay };
}
