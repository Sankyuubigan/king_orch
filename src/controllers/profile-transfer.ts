/**
 * T1 (PRP Android-gateway шаг 16): перенос настроек между устройствами.
 *
 * Своей бизнес-логики переноса здесь НЕТ: что едет, как сливается и как
 * проверяется — решает `api/profile_transfer.rs` (host). Контроллер только
 * показывает QR, читает поля и честно печатает отчёт импорта: «провайдеров
 * +2, ключей +3, комбо +1 (пропущено 0)» вместо безликого «готово».
 *
 * На мобиле есть сканер QR камерой (03.12.2026): ссылку `kingorch://pair?...`
 * с base64-ключом вручную на телефоне вставлять неудобно и легко испортить.
 * Сканер только ДОБЫВАЕТ текст и кладёт его в то же поле — дальше идёт тот же
 * `import_profile_from_qr`, второго пути импорта не появилось.
 */

import { invoke } from "@tauri-apps/api/core";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { scanQrFromCamera, showToast } from "../ui";
import type { ScanResult } from "../ui";
import { isMobilePlatform } from "../services";

interface QrResponse {
  qr_uri: string;
  qr_svg: string;
  pin: string;
  port: number;
  ttl_sec: number;
}

interface ImportReport {
  providers_added: number;
  providers_skipped: number;
  keys_added: number;
  keys_overwritten: number;
  combos_added: number;
  combos_skipped: number;
  relays_added: number;
  relays_overwritten: number;
  relays_skipped: number;
  relays_unbound: number;
  appearance_applied: boolean;
}

export interface ProfileTransferElements {
  showQr: HTMLButtonElement | null;
  cancel: HTMLButtonElement | null;
  qrArea: HTMLElement | null;
  qrSvg: HTMLElement | null;
  qrPin: HTMLElement | null;
  qrPort: HTMLElement | null;
  qrTtl: HTMLElement | null;
  qrUri: HTMLTextAreaElement | null;
  importUri: HTMLTextAreaElement | null;
  importUriBtn: HTMLButtonElement | null;
  scanQr: HTMLButtonElement | null;
  filePassword: HTMLInputElement | null;
  exportFileBtn: HTMLButtonElement | null;
  importFileBtn: HTMLButtonElement | null;
  optProviders: HTMLInputElement | null;
  status: HTMLElement | null;
}

export class ProfileTransferController {
  private el: ProfileTransferElements;
  /** Импорт уже идёт: второй запуск (кнопка + авто-импорт после скана)
   *  не должен стартовать параллельно — два импорта одного профиля
   *  писали бы конфиг наперегонки. */
  private importing = false;
  /** Камера уже открыта: повторный тап по «Сканировать» не открывает вторую. */
  private scanning = false;

  constructor(el: ProfileTransferElements) {
    this.el = el;
    this.bind();
  }

  private bind(): void {
    this.el.showQr?.addEventListener("click", () => { void this.showQr(); });
    this.el.cancel?.addEventListener("click", () => { void this.cancelExport(); });
    this.el.importUriBtn?.addEventListener("click", () => { void this.importFromUri(); });
    this.el.exportFileBtn?.addEventListener("click", () => { void this.exportToFile(); });
    this.el.importFileBtn?.addEventListener("click", () => { void this.importFromFile(); });
    // Камера — только там, где она есть по смыслу: на десктопе сканировать
    // QR нечем (ввод из буфера удобнее), кнопка скрыта в разметке и здесь
    // раскрывается по платформе. Платформа известна до конструктора
    // (main.ts: loadMachineCapabilities → initPlatformMarker → контроллеры).
    if (isMobilePlatform()) {
      if (this.el.scanQr) this.el.scanQr.style.display = "";
      this.el.scanQr?.addEventListener("click", () => { void this.scanFromCamera(); });
    }
  }

  private options() {
    // Один чекбокс на всю облачную часть профиля: провайдеры, их ключи,
    // комбо и релеи переносятся вместе (решение владельца 02.12.2026) —
    // разделять их бессмысленно, комбо без провайдеров не работают, а
    // провайдеры без релеев теряют маршрут. Снятая галочка оставляет
    // получателю его собственные провайдеры/ключи/комбо/релеи и переносит
    // только тему с переводчиком — это и написано в hint под чекбоксом.
    const includeCloud = this.el.optProviders?.checked ?? true;
    return {
      add_providers: includeCloud,
      add_combos: includeCloud,
      add_keys: includeCloud,
      add_relays: includeCloud,
      // Перезапись ключей — всегда: профиль переносят, чтобы получить рабочую
      // конфигурацию, а не чтобы сохранить старые ключи (решение владельца 02.12.2026).
      overwrite_keys: true,
      // Тема/переводчик едут всегда: чекбокса нет (решение владельца 02.12.2026).
      apply_appearance: true,
    };
  }

  private setStatus(text: string, kind: "info" | "ok" | "error" = "info"): void {
    const node = this.el.status;
    if (!node) return;
    node.textContent = text;
    node.style.color = kind === "error"
      ? "var(--danger, #d9534f)"
      : kind === "ok"
        ? "var(--success, #3c9)"
        : "var(--text-muted)";
  }

  private reportText(report: ImportReport): string {
    const parts = [
      `провайдеров +${report.providers_added}`,
      `ключей +${report.keys_added}`,
      `комбо +${report.combos_added}`,
      `релеев +${report.relays_added}`,
    ];
    if (report.providers_skipped > 0) parts.push(`провайдеров пропущено ${report.providers_skipped}`);
    if (report.combos_skipped > 0) parts.push(`комбо пропущено ${report.combos_skipped}`);
    if (report.relays_skipped > 0) parts.push(`релеев пропущено ${report.relays_skipped}`);
    if (report.keys_overwritten > 0) parts.push(`ключей перезаписано ${report.keys_overwritten}`);
    if (report.relays_overwritten > 0) parts.push(`релеев обновлено ${report.relays_overwritten}`);
    if (report.relays_unbound > 0) parts.push(`провайдеров отвязано от отсутствующих релеев: ${report.relays_unbound}`);
    if (report.appearance_applied) parts.push("тема и переводчик применены");
    return parts.join(", ");
  }

  private async showQr(): Promise<void> {
    this.setStatus("Готовлю профиль и поднимаю выдачу…");
    try {
      const res = await invoke<QrResponse>("export_profile_qr");
      if (this.el.qrSvg) this.el.qrSvg.innerHTML = res.qr_svg;
      if (this.el.qrPin) this.el.qrPin.textContent = res.pin;
      if (this.el.qrPort) this.el.qrPort.textContent = String(res.port);
      if (this.el.qrTtl) this.el.qrTtl.textContent = String(res.ttl_sec);
      if (this.el.qrUri) this.el.qrUri.value = res.qr_uri;
      if (this.el.qrArea) this.el.qrArea.style.display = "";
      if (this.el.cancel) this.el.cancel.style.display = "";
      this.setStatus(`QR готов, PIN ${res.pin}. Ссылка одноразовая: ${res.ttl_sec} сек.`, "ok");
    } catch (e) {
      this.setStatus(`Не удалось поднять выдачу профиля: ${e}`, "error");
    }
  }

  private async cancelExport(): Promise<void> {
    try {
      const cancelled = await invoke<boolean>("cancel_profile_export");
      if (this.el.qrArea) this.el.qrArea.style.display = "none";
      if (this.el.cancel) this.el.cancel.style.display = "none";
      this.setStatus(cancelled ? "Выдача отменена — ссылка больше не работает." : "Активной выдачи не было.");
    } catch (e) {
      this.setStatus(`Не удалось отменить выдачу: ${e}`, "error");
    }
  }

  /**
   * Камера → QR → текст → существующий импорт по ссылке.
   *
   * Разные исходы разведены явно: закрытая камера — не ошибка, «в кадре не
   * QR» — не ошибка, и только настоящий сбой декодера называется ошибкой.
   * После распознавания текст кладётся в поле ввода (пользователь видит, что
   * именно уйдёт) и сразу запускается тот же `importFromUri`.
   */
  private async scanFromCamera(): Promise<void> {
    if (this.scanning) {
      this.setStatus("Камера уже открыта — сфотографируйте QR-код.");
      return;
    }
    this.scanning = true;
    this.setStatus("Открываю камеру — наведите её на QR-код с другого устройства…");
    let res: ScanResult;
    try {
      res = await scanQrFromCamera();
    } finally {
      this.scanning = false;
    }
    if (res.kind === "cancelled") {
      this.setStatus("Сканирование отменено — ссылка не введена.");
      return;
    }
    if (res.kind === "error") {
      this.setStatus(`Сканер не смог прочитать снимок: ${res.message}`, "error");
      return;
    }
    if (res.kind === "no-qr") {
      this.setStatus(
        "В кадре не найден QR-код. Держите телефон ровнее и ближе, чтобы код занимал большую часть кадра.",
        "error",
      );
      return;
    }
    if (!/^kingorch:\/\/pair\?/i.test(res.text)) {
      // Чужой QR (ссылка, вайфай, платёжка): молча отправлять его в импорт нельзя —
      // вернём честный отказ с началом распознанного текста.
      this.setStatus(
        `Это не ссылка переноса профиля: распознано «${res.text.slice(0, 60)}». Нужен QR со ссылкой kingorch://pair?…`,
        "error",
      );
      return;
    }
    if (this.el.importUri) this.el.importUri.value = res.text;
    // Авто-импорт: второй тап по кнопке не нужен — сразу идём тем же путём,
    // что и кнопка «Забрать профиль по ссылке» (одна механика, не две).
    // Пустая/чужая ссылка сюда не доходит: выше есть проверка префикса,
    // а пустую строку отсекает сам `importFromUri`.
    this.setStatus("QR распознан, забираю профиль…");
    await this.importFromUri();
  }

  private async importFromUri(): Promise<void> {
    const uri = this.el.importUri?.value.trim() ?? "";
    if (!uri) {
      this.setStatus("Вставьте ссылку kingorch://pair?… — пустая строка ничего не импортирует.", "error");
      return;
    }
    if (this.importing) {
      // Двойной запуск (тап по кнопке во время авто-импорта после скана)
      // не должен стартовать второй импорт того же профиля.
      this.setStatus("Импорт уже идёт — дождитесь отчёта.");
      return;
    }
    this.importing = true;
    this.setStatus("Забираю профиль по ссылке…");
    try {
      const report = await invoke<ImportReport>("import_profile_from_qr", {
        uri,
        options: this.options(),
      });
      this.setStatus(`Импорт завершён: ${this.reportText(report)}.`, "ok");
      showToast("Профиль импортирован", "success");
    } catch (e) {
      this.setStatus(`Импорт не удался: ${e}`, "error");
    } finally {
      this.importing = false;
    }
  }

  private async exportToFile(): Promise<void> {
    const password = this.el.filePassword?.value ?? "";
    if (!password.trim()) {
      this.setStatus("Задайте пароль: без него файл не зашифровать.", "error");
      return;
    }
    try {
      const path = await saveDialog({
        title: "Сохранить профиль",
        defaultPath: "kingorch-profile.enc",
        filters: [{ name: "Профиль King Orch", extensions: ["enc"] }],
      });
      if (!path) {
        this.setStatus("Сохранение отменено — файл не создан.");
        return;
      }
      // Шифртекст двоичный: пишет Rust по пути, а не JS текстом.
      const written = await invoke<number>("export_profile_to_path", { path, password });
      this.setStatus(`Профиль сохранён: ${path} (${written} Б)`, "ok");
    } catch (e) {
      this.setStatus(`Экспорт не удался: ${e}`, "error");
    }
  }

  private async importFromFile(): Promise<void> {
    const password = this.el.filePassword?.value ?? "";
    if (!password.trim()) {
      this.setStatus("Задайте пароль: без него файл не расшифровать.", "error");
      return;
    }
    try {
      const picked = await openDialog({
        title: "Выбрать профиль",
        multiple: false,
        filters: [{ name: "Профиль King Orch", extensions: ["enc"] }],
      });
      const path = Array.isArray(picked) ? picked[0] : picked;
      if (!path) {
        this.setStatus("Выбор файла отменён.");
        return;
      }
      const report = await invoke<ImportReport>("import_profile_from_path", {
        path,
        password,
        options: this.options(),
      });
      this.setStatus(`Импорт из файла завершён: ${this.reportText(report)}.`, "ok");
      showToast("Профиль импортирован", "success");
    } catch (e) {
      this.setStatus(`Импорт из файла не удался: ${e}`, "error");
    }
  }
}
