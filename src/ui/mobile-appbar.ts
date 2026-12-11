/**
 * Мобильная шапка и её «листы» (PRP 261128_0153, M4).
 *
 * Только mobile: модуль не создаёт DOM, пока `body.platform-mobile` не выставлен
 * бутстраппером. Вся логика работает через уже существующие контроллеры/шину —
 * нового состояния и дублей селектов нет.
 *
 * Drawer сессий — настоящий off-canvas: в покое `translateX(-105%)` за левым
 * краем, открыт — `.open` → `translateX(0)` с плавным transition; подложка
 * затемняется fade'ом. Видимость ведётся КЛАССАМИ, не `hidden` (атрибут
 * мгновенно гасит анимацию) — `hidden` остаётся только как страховка
 * доступности после окончания анимации закрытия. Семантика системного Back
 * (M7, pushLayerEntry/popstate) от анимации не зависит: слой считается
 * открытым, пока есть класс `.open` у drawer/sheet.
 */

import { bus } from "../events";
import { fetchSessions, isMobilePlatform } from "../services";

type SettingsOpener = () => void;
type ChatRestorer = () => void;

/** Действия сессии — те же id, что у desktop-меню ⋮; выполняет SSOT
 *  `SessionController.runSessionAction` (контроллер остаётся владельцем). */
export type MobileSessionAction = "rename" | "copy" | "explore" | "delete";

interface MobileAppBarDeps {
  settingsOpener: SettingsOpener;
  restoreChat: ChatRestorer;
  newChat: () => void;
  /** Действие из ⋮-меню строки drawer: пробрасывается в SessionController. */
  sessionAction?: (action: MobileSessionAction, id: string, title: string) => void;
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
   *  `body.mobile-settings-open` прячет #chat-tab-slot и все .view, кроме #view-settings. */
  closeSettingsOverlay: () => void;
}

/** Длительность анимации drawer/backdrop — тот же бюджет, что в styles.css
 *  (`--mobile-overlay-ms`). Таймеры закрытия держатся на этом значении. */
const OVERLAY_MS = 280;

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

  // ── Анимация слоёв: классы вместо hidden ──
  // Открытие: снять hidden, в следующем кадре (rAF) добавить .open — иначе
  // браузер не увидит начальное состояние и transition не сработает.
  // Закрытие: снять .open, скрыть (hidden) по окончании transition через
  // таймер OVERLAY_MS (и transitionend — подстраховка, идемпотентна).
  const hideTimers = new Map<HTMLElement, number>();
  // Флаги открытия — синхронная правда для closeOverlays/Back. Класс `.open`
  // добавляется в rAF, и в том же тике после клика по бургеру узел ещё без
  // класса: проверка «открыт ли слой» по классу теряла бы popLayerEntry при
  // закрытии своей же кнопкой.
  let drawerOpen = false;
  let sheetOpen = false;

  const showLayer = (node: HTMLElement) => {
    const pending = hideTimers.get(node);
    if (pending) {
      clearTimeout(pending);
      hideTimers.delete(node);
    }
    node.hidden = false;
    requestAnimationFrame(() => node.classList.add("open"));
  };

  const hideLayer = (node: HTMLElement) => {
    if (node.hidden) return;
    node.classList.remove("open");
    const pending = hideTimers.get(node);
    if (pending) clearTimeout(pending);
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      node.removeEventListener("transitionend", finish);
      hideTimers.delete(node);
      node.hidden = true;
    };
    node.addEventListener("transitionend", finish);
    hideTimers.set(node, window.setTimeout(finish, OVERLAY_MS + 40));
  };

  const isOpen = (node: HTMLElement): boolean =>
    node === drawer ? drawerOpen : node === sheet ? sheetOpen : !node.hidden;

  const closeSessionMenus = (): void => {
    drawer.querySelectorAll(".mobile-session-menu.open").forEach((m) =>
      m.classList.remove("open"),
    );
  };

  const closeOverlays = (): boolean => {
    if (!sheetOpen && !drawerOpen) return false;
    sheetOpen = false;
    drawerOpen = false;
    closeSessionMenus();
    hideLayer(sheet);
    hideLayer(drawer);
    hideLayer(backdrop);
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
    showLayer(backdrop);
  };

  const openDrawer = (): void => {
    closeOverlays();
    drawerOpen = true;
    openBackdrop();
    showLayer(drawer);
    pushLayerEntry();
    void renderSessions();
  };

  const openSheet = (): void => {
    closeOverlays();
    sheetOpen = true;
    openBackdrop();
    showLayer(sheet);
    pushLayerEntry();
    renderSheet();
  };

  menu.addEventListener("click", () => {
    if (isOpen(drawer)) {
      closeOverlaysByUser();
      return;
    }
    openDrawer();
  });

  pill.addEventListener("click", () => {
    if (isOpen(sheet)) {
      closeOverlaysByUser();
      return;
    }
    openSheet();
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

  // ── Свайп влево по drawer закрывает его (жест, не единственный путь) ──
  let swipeStartX: number | null = null;
  let swipeStartY = 0;
  drawer.addEventListener("pointerdown", (e) => {
    swipeStartX = e.clientX;
    swipeStartY = e.clientY;
  });
  drawer.addEventListener("pointerup", (e) => {
    if (swipeStartX === null) return;
    const dx = e.clientX - swipeStartX;
    const dy = Math.abs(e.clientY - swipeStartY);
    swipeStartX = null;
    // Закрываем только явный горизонтальный свайп влево: короткий вертикальный
    // скролл списка (dy>dx) и тап по строке сдвигами не считаются.
    if (dx < -60 && Math.abs(dx) > dy * 1.5) closeOverlaysByUser();
  });
  drawer.addEventListener("pointercancel", () => {
    swipeStartX = null;
  });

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

  /** ⋮-меню строки сессии: те же 4 действия, что desktop (sessions.ts),
   *  explore на мобильной платформе честно называется «Поделиться файлом»
   *  (Проводника на Android нет — бэкенд молча глотал xdg-open). */
  function buildSessionMenu(
    id: string,
    title: string,
  ): HTMLElement {
    const menu = el("div", "mobile-session-menu");
    const mobile = isMobilePlatform();
    const items: Array<{ action: MobileSessionAction; icon: string; label: string; danger?: boolean }> = [
      { action: "rename", icon: "✏️", label: "Переименовать" },
      { action: "copy", icon: "📋", label: "Копировать в буфер" },
      mobile
        ? { action: "explore", icon: "📤", label: "Поделиться файлом .md" }
        : { action: "explore", icon: "📁", label: "Проводник" },
      { action: "delete", icon: "🗑️", label: "Удалить", danger: true },
    ];
    for (const item of items) {
      const btn = el("button", item.danger ? "mobile-session-menu-item danger" : "mobile-session-menu-item");
      btn.type = "button";
      const ico = el("span", "menu-ico");
      ico.textContent = item.icon;
      btn.append(ico, document.createTextNode(item.label));
      btn.dataset.action = item.action;
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        closeSessionMenus();
        deps.sessionAction?.(item.action, id, title);
      });
      menu.appendChild(btn);
    }
    return menu;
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
        const title = typeof s.title === "string" && s.title.trim()
          ? s.title.trim()
          : "Без названия";
        const row = el("div", "mobile-session-row");
        const openBtn = el("button", "mobile-session-item");
        openBtn.type = "button";
        openBtn.textContent = title;
        openBtn.addEventListener("click", () => {
          closeOverlays();
          bus.emit("session:open", s.id);
        });
        const actions = el("div", "mobile-session-actions");
        const menuBtn = el("button", "mobile-session-menu-btn");
        menuBtn.type = "button";
        menuBtn.textContent = "⋮";
        menuBtn.setAttribute("aria-label", `Действия: ${title}`);
        const menu = buildSessionMenu(s.id, title);
        menuBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          const willOpen = !menu.classList.contains("open");
          closeSessionMenus();
          if (willOpen) menu.classList.add("open");
        });
        actions.append(menuBtn, menu);
        row.append(openBtn, actions);
        sessionList.appendChild(row);
      }
    } catch (error) {
      sessionList.innerHTML = "";
      const hint = el("div", "mobile-sheet-hint");
      hint.textContent = `Не удалось загрузить сессии: ${error}`;
      sessionList.appendChild(hint);
    }
  }

  // После rename/delete SSOT эмитит session:changed/session:deleted — drawer
  // перерисовывает список сам (иначе удалённая сессия осталась бы в шторке).
  bus.on("session:changed", () => {
    if (!bar.isConnected || !isOpen(drawer)) return;
    void renderSessions();
  });
  bus.on("session:deleted", () => {
    if (!bar.isConnected || !isOpen(drawer)) return;
    void renderSessions();
  });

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
