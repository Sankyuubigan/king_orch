import { machineCapabilities } from "./MachineCapabilities";

/**
 * Маркер мобильной платформы для UI (PRP 261128_0153, M3/G5).
 * Источник правды — поле `platform` в снимке get_capabilities (M3):
 * отдельная Rust-команда не нужна (§0.7), а userAgent/navigator в WebView
 * не надёжны. Снимок загружается до первого рендера.
 */
let mobile = false;

export function isMobilePlatform(): boolean {
  return mobile;
}

/** Ставим body.platform-mobile до первого рендера. */
export function initPlatformMarker(): void {
  mobile = machineCapabilities()?.platform === "android";
  document.body.classList.toggle("platform-mobile", mobile);
}
