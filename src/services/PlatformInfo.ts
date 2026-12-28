import { invoke } from "@tauri-apps/api/core";

/**
 * Маркер мобильной платформы для UI (PRP 261128_0153, M3/G5).
 * Источник правды — команда `get_platform`: compile-time факт бинаря
 * (SSOT в Rust — `infra::capabilities::current_platform`), НЕ зависит от
 * реестра возможностей и setup — гонка со стартом webview невозможна.
 * UA — только диагностический трипваер (никогда не переключает UI).
 */
let mobile = false;
let tripwireLogged = false;

export function isMobilePlatform(): boolean {
  return mobile;
}

/** Ставим body.platform-mobile до первого рендера. */
export async function initPlatformMarker(): Promise<void> {
  try {
    const platform = await invoke<string>("get_platform");
    if (platform === "android") {
      mobile = true;
    } else {
      mobile = false;
      if (platform !== "desktop") {
        console.error(`[PlatformInfo] неожиданная платформа от get_platform: ${String(platform)}`);
      }
    }
  } catch (e) {
    // Fail-closed = desktop, но ошибка громкая (без тихого залипания).
    mobile = false;
    console.error("[PlatformInfo] не удалось получить платформу через get_platform:", e);
  }
  document.body.classList.toggle("platform-mobile", mobile);
  if (!mobile && !tripwireLogged && /Android/i.test(navigator.userAgent)) {
    tripwireLogged = true;
    console.error(
      "[PlatformInfo] несоответствие: Android User-Agent, но маркер platform-mobile НЕ выставлен",
    );
  }
}
