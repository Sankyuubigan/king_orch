import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { invoke } from "@tauri-apps/api/core";
import {
  checkForUpdate,
  downloadAndInstallUpdate,
  isMobilePlatform,
  type AppUpdate,
} from "@my-tauri-plugins/plugin-about-updates";
import { showToast } from "../ui";
import { trackError } from "../telemetry";
import { bus } from "../events";

export interface UpdatePopupElements {
  container: HTMLElement;
  btnUpdate: HTMLButtonElement;
  btnLater: HTMLButtonElement;
}

interface GithubUpdateInfo {
  version: string;
  url: string;
  notes: string;
}

export class UpdatePopupController {
  private el: UpdatePopupElements;
  private pendingUpdate: Update | null = null;
  private pendingGithub: GithubUpdateInfo | null = null;
  private pendingMobile: AppUpdate | null = null;

  constructor(el: UpdatePopupElements) {
    this.el = el;
    this.el.btnUpdate.addEventListener("click", () => this.install());
    this.el.btnLater.addEventListener("click", () => this.hide());
  }

  /** Проверка при старте приложения. Показывает попап, если есть новая версия. */
  async checkOnStartup(): Promise<boolean> {
    this.hide();
    // Android: tauri-plugin-updater и команда check_github_release_update на
    // телефоне не зарегистрированы (mobile-список команд в lib.rs — без
    // api::updater), поэтому оба десктопных пути упали бы в catch и плашка
    // «обновление доступно» не появилась бы никогда. Проверка телефона —
    // команда плагина `plugin:about-updates|check_update`; разветвление
    // платформы делает адаптер плагина (SSOT — isMobilePlatform), второй
    // проверки не заводим.
    if (isMobilePlatform()) {
      try {
        const update = await checkForUpdate();
        if (update) {
          this.pendingMobile = update;
          this.el.btnUpdate.innerText = "Скачать и установить";
          this.show();
          bus.emit("app:update-available", true);
          return true;
        }
      } catch (e: any) {
        void trackError("updatePopup.checkOnStartup.android", e);
      }
      bus.emit("app:update-available", false);
      return false;
    }
    // 1. Основной путь: tauri-plugin-updater (raw.githubusercontent.com).
    try {
      const update = await check();
      if (update) {
        this.pendingUpdate = update;
        this.show();
        bus.emit("app:update-available", true);
        return true;
      }
    } catch (e: any) {
      // Проверка при старте не должна мешать работе; идём в fallback.
      void trackError("updatePopup.checkOnStartup.plugin", e);
    }
    // 2. Резервный путь: GitHub Releases API (если raw.githubusercontent.com заблокирован).
    try {
      const info = await invoke<GithubUpdateInfo | null>("check_github_release_update");
      if (info) {
        this.pendingGithub = info;
        this.show();
        bus.emit("app:update-available", true);
        return true;
      }
    } catch (e: any) {
      void trackError("updatePopup.checkOnStartup.github", e);
    }
    bus.emit("app:update-available", false);
    return false;
  }

  private show() {
    this.el.container.style.display = "block";
  }

  private hide() {
    this.el.container.style.display = "none";
  }

  private async install() {
    this.el.btnUpdate.disabled = true;
    this.el.btnLater.disabled = true;
    try {
      // Android: установка = скачать APK и открыть системный установщик.
      // downloadAndInstall внутри AppUpdate уже платформенный
      // (`plugin:about-updates|install_update`).
      if (this.pendingMobile) {
        this.el.btnUpdate.innerText = "Скачивание...";
        await downloadAndInstallUpdate(this.pendingMobile);
        // Системный установщик открыт; приложение живёт до подтверждения
        // установки пользователем, перезапуск делает система после APK.
        showToast("Установщик обновления открыт", "info");
        this.el.btnUpdate.disabled = false;
        this.el.btnLater.disabled = false;
        this.el.btnUpdate.innerText = "Скачать и установить";
        this.hide();
        return;
      }
      // Резервный путь установки (GitHub Releases API).
      if (this.pendingGithub) {
        this.el.btnUpdate.innerText = "Скачивание...";
        await invoke("install_update_from_github", {
          url: this.pendingGithub.url,
          version: this.pendingGithub.version,
        });
        // Приложение закрывается само (install_update_from_github → app.exit(0)),
        // перезапуск выполняет NSIS-инсталлер. Сюда не возвращаемся.
        return;
      }

      // Основной путь установки (tauri-plugin-updater).
      const update = (await check()) ?? this.pendingUpdate;
      if (!update) {
        showToast("Обновление не найдено.", "info");
        this.hide();
        return;
      }
      this.pendingUpdate = update;
      this.el.btnUpdate.innerText = "Установка...";
      await update.downloadAndInstall();
      this.el.btnUpdate.innerText = "Перезапуск...";
      await relaunch();
    } catch (e: any) {
      showToast(`Ошибка обновления: ${e}`, "error");
      void trackError("updatePopup.install", e);
      this.el.btnUpdate.disabled = false;
      this.el.btnLater.disabled = false;
      this.el.btnUpdate.innerText = "Обновить и перезапустить";
    }
  }
}
