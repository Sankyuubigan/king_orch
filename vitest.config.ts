import { defineConfig } from "vitest/config";

export default defineConfig({
  // Плагины из `cross-app-plugins` — `file:`-зависимости со СВОИМ node_modules:
  // без dedupe `@tauri-apps/api` из плагина и из хоста — два разных модуля, и
  // `vi.mock('@tauri-apps/api/core')` не перехватывает вызовы плагина.
  resolve: {
    dedupe: [
      "@tauri-apps/api",
      "@tauri-apps/plugin-updater",
      "@tauri-apps/plugin-shell",
      "@my-tauri-plugins/plugin-logs",
    ],
  },
  test: {
    environment: "jsdom",
    include: ["test/**/*.test.ts"],
  },
});
