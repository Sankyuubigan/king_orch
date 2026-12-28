import { invoke } from "@tauri-apps/api/core";

/**
 * Снимок реестра возможностей машины (PRP 261128_0153 §B4).
 * Бэкенд строит его ОДИН раз при старте (infra/capabilities.rs, B1);
 * фронт читает готовый вердикт через get_capabilities и показывает
 * недоступное дизейблом + причиной (tooltip), а не падением в рантайме.
 */
export interface MachineCapabilityEntry {
  /** snake_case id из platform_contract::capability::CapabilityId. */
  id: string;
  available: boolean;
  /** `available` | `unavailable:<reason>` — машиночитаемый ключ. */
  state: string;
  /** Подсказка «что сделать, чтобы стало доступно» (только для недоступных). */
  hint: string | null;
}

export interface MachineCapabilitiesSnapshot {
  /** `"android" | "desktop"` (диагностика); маркер UI — из `get_platform`. */
  platform?: string;
  capabilities: MachineCapabilityEntry[];
}

let snapshot: MachineCapabilitiesSnapshot | null = null;
let inFlight: Promise<MachineCapabilitiesSnapshot | null> | null = null;

/**
 * Загружает снимок один раз за запуск приложения (реестр статичен: пробники
 * не перечитываются в рантайме). Повторные вызовы отдают закэшированное;
 * параллельные — один общий запрос (single-flight). Ошибка не кэшируется:
 * следующий вызов снова попробует invoke (таймерных ретраев нет).
 */
export async function loadMachineCapabilities(): Promise<MachineCapabilitiesSnapshot | null> {
  if (snapshot) return snapshot;
  if (inFlight) return inFlight;
  inFlight = (async () => {
    try {
      snapshot = await invoke<MachineCapabilitiesSnapshot>("get_capabilities");
      return snapshot;
    } catch (e) {
      // Честно в консоль и null — потребители обязаны трактовать null как
      // fail-closed (недоступное не предлагается), как и B2-фильтр тулов.
      console.warn("[MachineCapabilities] снимок недоступен:", e);
      snapshot = null;
      return null;
    } finally {
      inFlight = null;
    }
  })();
  return inFlight;
}

/** Текущий снимок (null = ещё не загружен / загрузка не удалась). */
export function machineCapabilities(): MachineCapabilitiesSnapshot | null {
  return snapshot;
}

/** Возможность доступна? Нет снимка → false (fail-closed, §0.7). */
export function isCapabilityAvailable(id: string): boolean {
  const entry = snapshot?.capabilities.find((c) => c.id === id);
  return entry ? entry.available : false;
}

/** Человекочитаемая причина недоступности (null у доступных и без снимка). */
export function capabilityHint(id: string): string | null {
  const entry = snapshot?.capabilities.find((c) => c.id === id);
  return entry && !entry.available ? entry.hint : null;
}

/** Тест-хелпер (vitest): подмена снимка без invoke. Прод-код его не зовёт. */
export function setMachineCapabilitiesForTests(s: MachineCapabilitiesSnapshot | null): void {
  snapshot = s;
}
