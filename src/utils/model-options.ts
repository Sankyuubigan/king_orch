import { store } from "../store";
import { capabilityHint, isCapabilityAvailable } from "../services";
import { agentOptionLabel, visibleAgentEntries } from "./agent-visibility";

/// Маппит сырой id/author агента в отображаемое имя из каталога (frontmatter `name`).
/// Если агент не найден — возвращает входную строку как есть (совместимость).
export function getAgentDisplayName(authorOrId?: string | null): string | undefined {
  if (!authorOrId) return undefined;
  const agent = store.agents.find(a => a.id === authorOrId);
  return agent?.name || authorOrId;
}

/// Префиксы значений комбо облачных роутеров в списке моделей.
/// `9router` скрыт из выбора 05.12.2026 (решение владельца: Gateway полностью
/// его заменяет), но префикс сохраняется: сохранённые старые модели должны
/// оставаться распознаваемыми как облачные и давать честную ошибку на запросе,
/// а не теряться/падать. Удаление 9Router — отдельная задача в будущем
/// (кандидат на удаление, см. docs/ARCHITECTURE.md).
export const CLOUD_ROUTER_PREFIXES: Record<string, string> = {
  "9router": "9router:",
  "gateway": "gateway:",
};

/// Роутеры, которые БОЛЬШЕ НЕ показываются в списке выбора моделей.
/// В списке облачных опций остаётся только Gateway. Совпадение с
/// CLOUD_ROUTER_PREFIXES — намеренное: путь остаётся облачным (isCloudModelPath),
/// скрыт только пункт выбора. Пока список — единственный источник правды по UI,
/// добавление сюда роутера = его скрытие по всем платформам (desktop + mobile).
export const HIDDEN_CLOUD_ROUTERS: ReadonlySet<string> = new Set(["9router"]);

/// «Внешняя» модель: ни локального движка, ни mmproj, ни параметров сэмплинга.
export function isCloudModelPath(path?: string | null): boolean {
  if (!path) return false;
  return Object.values(CLOUD_ROUTER_PREFIXES).some(prefix => path.startsWith(prefix));
}

function capabilityIcons(meta?: { uncen?: boolean; vision?: boolean; audio?: boolean }): string {
  const out: string[] = [];
  if (meta?.uncen) out.push("😈");
  if (meta?.vision) out.push("👁️");
  if (meta?.audio) out.push("🎵");
  return out.join(" ");
}

function applyModelValue(select: HTMLSelectElement, value: string): boolean {
  if (!Array.from(select.options).some(option => option.value === value)) return false;
  select.value = value;
  return true;
}

/// Пункт «модель не выбрана»: честное пустое состояние вместо молчаливой
/// подстановки первого пункта, когда сохранённая модель недоступна на этом
/// устройстве (Android без локальных моделей) или исчезла из каталога.
const NO_MODEL_HINT = "⚠️ Модель недоступна — выберите из списка";

function selectNoModel(select: HTMLSelectElement) {
  const hint = document.createElement("option");
  hint.value = "";
  hint.textContent = NO_MODEL_HINT;
  hint.disabled = true;
  select.insertBefore(hint, select.firstChild);
  select.value = "";
}

/// Сохранённая облачная модель, чьи комбо ещё не загружены, — это НЕ
/// «недоступная» модель, а ожидание каталога: молчаливый первый пункт тут
/// тоже запрещён, но и предупреждать не о чем (каталог придёт и выбор встанет).
function isPendingCloudModel(value: string): boolean {
  if (!isCloudModelPath(value)) return false;
  const router = Object.keys(CLOUD_ROUTER_PREFIXES).find(r => value.startsWith(CLOUD_ROUTER_PREFIXES[r]));
  if (!router) return false;
  const combos = store.cloudRouterCombos[router];
  return !combos || combos.length === 0;
}

/// ЕДИНЫЙ путь «пользователь выбрал модель»: обновляет источник, который
/// читает новый чат (store.lastModel). Без этого новый чат строил селект по
/// устаревшему значению и молча падал на первый пункт (баг Android: «новый
/// чат всегда Grok»). Вызывается из обработчика смены модели в чате.
export function rememberModelChoice(value: string | null | undefined): void {
  store.lastModel = value?.trim() || null;
}

/// Заполняет select моделей (локальные .gguf + optgroup «Облачные роутеры»)
/// из общих каталогов Store. ЕДИНСТВЕННЫЙ владелец выбора: захватывает его
/// ДО уничтожения опций и восстанавливает после сборки списка — перерисовка
/// каталога (model-catalog-changed) не подменяет выбранное юзером.
export function fillModelSelect(select: HTMLSelectElement | null) {
  if (!select) return;
  // Захват ДО innerHTML="": позже select.value — уже первый опшен,
  // выбор юзера уничтожен. Регресс 09.11.26: current читался после
  // пересоздания опций, и явный выбор молча подменялся первой локальной
  // моделью (репорт: обновил модели провайдера в дашборде шлюза —
  // выбранные в чате модели поменялись сами).
  const current = select.value;
  const explicit = select.dataset.modelExplicit === "true";
  select.innerHTML = "";
  // B4 (PRP 261128_0153): недоступное — дизейбл + причина в tooltip, а не
  // падение в рантайме. Локальный инференс требует установленного движка
  // (возможность local_inference); без него пункты видны, но не выбираются.
  const localOk = isCapabilityAvailable("local_inference");
  const localReason = capabilityHint("local_inference") ?? "снимок возможностей недоступен";
  for (const m of store.models) {
    const o = document.createElement("option");
    o.value = m;
    const fileName = m.split(/[/\\]/).pop() || m;
    const badges = m ? capabilityIcons(store.capabilities[m]) : "";
    o.text = fileName + (badges ? `  ${badges}` : "");
    if (localOk) {
      o.title = fileName;
    } else {
      o.disabled = true;
      o.title = `Локальный инференс недоступен: ${localReason}`;
    }
    select.appendChild(o);
  }
  renderCloudRouterOptions(select);
  // Восстановление — только здесь (SSOT): явный выбор юзера важнее lastModel.
  if (explicit && current) {
    // Явный выбор юзера исчез из каталога (например, после refresh моделей
    // провайдера) — падаем на первый пункт, но НЕ молча: пишем в лог.
    if (!applyModelValue(select, current)) {
      console.warn(`[fillModelSelect] Выбранная модель «${current}» исчезла из каталога — переключение на первый доступный пункт`);
    }
  } else if (store.lastModel) {
    // Сохранённая модель недоступна (нет на устройстве / исчезла из каталога).
    // Молчаливая подстановка первого пункта запрещена: юзер видел «Grok» и
    // думал, что это его выбор (баг Android «новый чат всегда Grok»).
    if (!applyModelValue(select, store.lastModel)) {
      if (!isPendingCloudModel(store.lastModel)) {
        console.warn(`[fillModelSelect] Сохранённая модель «${store.lastModel}» недоступна в каталоге — выбор не подставлен, требуется выбрать модель вручную`);
      }
      selectNoModel(select);
    }
  }
  syncModelSelectTitle(select);
}

/// Хинт селекта = полное имя выбранной модели (title выбранной опции);
/// пока ничего не выбрано — нейтральный «Выбор модели».
export function syncModelSelectTitle(select: HTMLSelectElement | null) {
  if (!select) return;
  const selected = Array.from(select.options).find(o => o.value === select.value);
  select.title = selected?.title || "Выбор модели";
}

/// Рисует optgroup «Облачные роутеры» поверх локальных моделей. Чистая
/// дорисовка списка: select.value не трогает — политика выбора живёт только
/// в fillModelSelect (SSOT). Прежнее восстановление здесь читало current
/// уже ПОСЛЕ пересоздания опций fillModelSelect и подменяло выбор первой
/// локальной моделью (баг потери выбора 09.11.26) — потому изъято.
export function renderCloudRouterOptions(select: HTMLSelectElement | null) {
  if (!select) return;
  select.querySelector('optgroup[label="Облачные роутеры"]')?.remove();

  const allCombos = Object.entries(store.cloudRouterCombos).flatMap(([router, combos]) =>
    combos.map(c => ({ ...c, router }))
  );
  // capabilities SSOT: у каждого роутера СВОЙ вердикт. `node_runtime` — это
  // 9Router (на Android его нет), `cloud_gateway` — наш встроенный шлюз (G2).
  // Раньше все облачные опции гейтились по `node_runtime`, из-за чего рабочий
  // gateway на телефоне показывался дизейбнутым.
  const capabilityForRouter = (router: string) =>
    router === "gateway" ? "cloud_gateway" : "node_runtime";
  const routerAvailable: Record<string, boolean> = {};
  for (const router of Object.keys(store.cloudRouterCombos)) {
    routerAvailable[router] = isCapabilityAvailable(capabilityForRouter(router));
  }
  const filtered = allCombos.filter(c => routerAvailable[c.router]);

  // Скрытие роутеров из выбора — ЕДИНАЯ политика в HIDDEN_CLOUD_ROUTERS
  // (desktop и mobile одинаково): плашка «Облачные модели» показывает только
  // Gateway. Раньше 9Router скрывался только на mobile; с 05.12.2026 он скрыт
  // всегда по решению владельца — Gateway полностью его заменяет.
  const visible = filtered.filter(c => !HIDDEN_CLOUD_ROUTERS.has(c.router));

  if (!visible.length) {
    // Группа уже удалена выше — выбор мог молча упасть на локальную модель.
    syncModelSelectTitle(select);
    return;
  }
  
  const group = document.createElement("optgroup");
  group.label = "Облачные роутеры";
  // Префикс роутера в тексте нужен, только когда видимых роутеров несколько:
  // иначе одинаковое «[gateway]» на каждой строке — шум без информации
  // (решение владельца 11.12.2026: gateway — единственный источник облачных
  // моделей). Появится второй видимый роутер — префикс вернётся сам, и комбо
  // из разных шлюзов не перепутаются. Значение (value) не меняется никогда.
  const visibleRouters = new Set(visible.map(c => c.router)).size;
  for (const c of visible) {
    const o = document.createElement("option");
    o.value = `${CLOUD_ROUTER_PREFIXES[c.router]}${c.name}`;
    o.text = visibleRouters > 1 ? `☁️ [${c.router}] ${c.name}` : `☁️ ${c.name}`;
    o.title = c.name;
    group.appendChild(o);
  }
  select.appendChild(group);
  syncModelSelectTitle(select);
}

/// Заполняет select агентов по выбору пользователя (`store.agentVisibility`).
/// Порядок пунктов = порядок в конфиге, поэтому НЕ сортируем (SSOT).
export function fillAgentSelect(select: HTMLSelectElement | null) {
  if (!select) return;
  const prev = select.value;
  select.innerHTML = "";

  const entries = visibleAgentEntries();
  if (entries.length === 0) {
    // Честное пустое состояние вместо молчаливо неработающего select.
    const hint = document.createElement("option");
    hint.value = "";
    hint.textContent = "⚠️ Агенты не выбраны — настройте в Настройках";
    hint.disabled = true;
    select.appendChild(hint);
    select.value = "";
    // Показывать нечего: нет агента — нет и его пути (иначе title давно
    // выбранного другого остался бы висеть поверх пустого состояния).
    select.title = "";
    return;
  }

  for (const e of entries) {
    const o = document.createElement("option");
    o.value = e.id;
    o.text = agentOptionLabel(e);
    // Подсказка «где физически лежит файл агента»: рисует ФАКТИЧЕСКИЙ путь,
    // а не сваренный из иконки отображаемый заголовок пункта. `source_path`
    // приходит от бэкенда (он знает agents_dir); в ручных литералах/старых
    // моках поля нет — тогда показываем относительный, но не молчим.
    o.title = e.source_path || e.rel_path;
    select.appendChild(o);
  }
  if (prev && Array.from(select.options).some(o => o.value === prev)) select.value = prev;
  else if (store.lastAgent && Array.from(select.options).some(o => o.value === store.lastAgent)) select.value = store.lastAgent;
  else if (prev) {
    // Выбранный агент исчез из списка (пользователь убрал его в настройках).
    console.warn(`[fillAgentSelect] Агент «${prev}» больше не выбран — переключение на первый доступный`);
  }
  // Тултип на ЗАКРЫТОМ селекте — путь выбранного агента (наведение на свёрнутый
  // список тоже показывает, какой файл редактируешь; option.title исключает
  // лишь сам момент, когда список раскрыт).
  const selected = Array.from(select.options).find(o => o.value === select.value);
  select.title = selected?.value ? (selected.title || "") : "";
}