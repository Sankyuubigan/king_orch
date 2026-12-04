#!/usr/bin/env node
// P2-1: детерминированный staging фронтенда и bundled-ресурсов в Android-проект.
//
// Причина: копирование dist -> gen/android/app/src/main/assets идёт ПОВЕРХ каталога,
// старые хешированные чанки не удаляются. Доказано на артефакте: в подписанном APK
// от 29.11.2026 лежали ТРИ разных index-*.js (index-qQ1VOa0S, index-D3Iq8n_P,
// index-5325376f-*), а gen/index.html ссылался на бандл, которого уже нет в dist.
// Итог: в пакет попадал устаревший фронтенд, размер APK рос на каждой сборке.
//
// Здесь staging-каталог сначала полностью очищается, затем наполняется из
// единственного источника: dist/ (фронтенд) и репозиторий (agents/, sampling_presets.json).
// Каталог src-tauri/gen/** в git не отслеживается — это чистый артефакт сборки.
//
// Скрипт терпим к отсутствию Android-проекта: на десктопной сборке (без
// tauri android init) он просто выходит с кодом 0, чтобы не ломать build.bat.

const fs = require("node:fs");
const path = require("node:path");

const root = path.resolve(__dirname, "..");
const assetsDir = path.join(root, "src-tauri", "gen", "android", "app", "src", "main", "assets");
const distDir = path.join(root, "dist");

function fail(msg) {
  console.error(`[stage-android-assets] ОШИБКА: ${msg}`);
  process.exit(1);
}

function rmrf(p) {
  fs.rmSync(p, { recursive: true, force: true });
}

function countFiles(dir) {
  let n = 0;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) n += countFiles(path.join(dir, entry.name));
    else n += 1;
  }
  return n;
}

if (!fs.existsSync(assetsDir)) {
  console.log(`[stage-android-assets] Android-проекта нет (${assetsDir}) — пропуск`);
  process.exit(0);
}

// Десктопная сборка тоже гоняет beforeBuildCommand: не тратим её время на
// Android-стейджинг. Переменную ставит Tauri CLI; если её нет (ручной вызов
// `npm run stage:android`, старый CLI) — работаем, чтобы стейджинг не пропал молча.
const platform = process.env.TAURI_ENV_PLATFORM;
if (platform && platform !== "android") {
  console.log(`[stage-android-assets] платформа '${platform}' — пропуск (не android)`);
  process.exit(0);
}

const distIndex = path.join(distDir, "index.html");
if (!fs.existsSync(distIndex)) {
  fail(`нет ${distIndex} — сначала соберите фронтенд (npm run build)`);
}

// 1. Фронтенд: assets/ и index.html — только из dist.
rmrf(path.join(assetsDir, "assets"));
fs.cpSync(path.join(distDir, "assets"), path.join(assetsDir, "assets"), { recursive: true });
fs.copyFileSync(distIndex, path.join(assetsDir, "index.html"));

// 2. Bundled-ресурсы: agents/ и sampling_presets.json.
//
// ПОЧЕМУ В dist, А НЕ ТОЛЬКО В assets APK (корень бага «пропали все агенты»):
// `mobile_assets::materialize()` перечисляет файлы через `asset_resolver().iter()`,
// а этот резолвер в Tauri 2 содержит ТОЛЬКО `frontendDist` (EmbeddedAssets из
// tauri-codegen/src/context.rs:179-200), встроенный в .so. `bundle.resources`
// кладутся Gradle'ом в `assets/` APK, но Rust-резолвер их НЕ видит — отсюда
// на устройстве было «в APK не найдено ни одного ассета 'agents/'», хотя
// unzip показывал 275 файлов. Кладём агентов в dist/, чтобы они попали в
// EmbeddedAssets и стали видны на всех платформах штатным путём.
const distAgents = path.join(distDir, "agents");
rmrf(distAgents);
fs.cpSync(path.join(root, "agents"), distAgents, { recursive: true });
fs.copyFileSync(
  path.join(root, "sampling_presets.json"),
  path.join(distDir, "sampling_presets.json"),
);

// Дублируем в staging-каталог APK: там их читает Android AssetManager,
// и они остаются в пакете как `bundle.resources` (десктопный контракт цел).
rmrf(path.join(assetsDir, "agents"));
fs.cpSync(path.join(root, "agents"), path.join(assetsDir, "agents"), { recursive: true });
fs.copyFileSync(
  path.join(root, "sampling_presets.json"),
  path.join(assetsDir, "sampling_presets.json"),
);

// 3. Манифест: разрешение на установку APK-обновления (J, 04.12.2026).
//
// Без `<uses-permission android:name="android.permission.REQUEST_INSTALL_PACKAGES"/>`
// система отказывает в ACTION_VIEW на APK с INSTALL_FAILED_PERMISSION_MODEL_DOWNGRADE
// (Android 8+ требует явного разрешения на «установку неизвестных приложений»).
// Манифест `src-tauri/gen/**` в .gitignore — значит патч обязан быть здесь, иначе
// он потеряется при следующем `tauri android init`. Патч идемпотентен: если
// разрешение уже объявлено, файл не переписывается.
const manifestPath = path.join(root, "src-tauri", "gen", "android", "app", "src", "main", "AndroidManifest.xml");
if (fs.existsSync(manifestPath)) {
  const manifest = fs.readFileSync(manifestPath, "utf8");
  if (manifest.includes("android.permission.REQUEST_INSTALL_PACKAGES")) {
    console.log("[stage-android-assets] REQUEST_INSTALL_PACKAGES уже объявлен — манифест не менялся");
  } else {
    const anchor = '<uses-permission android:name="android.permission.INTERNET" />';
    if (!manifest.includes(anchor)) {
      fail(`в AndroidManifest.xml нет якоря ${anchor} — некуда вставить REQUEST_INSTALL_PACKAGES`);
    }
    const patched = manifest.replace(
      anchor,
      `${anchor}\n    <!-- Самообновление APK (J): системный установщик требует это разрешение. -->\n    <uses-permission android:name="android.permission.REQUEST_INSTALL_PACKAGES" />`,
    );
    fs.writeFileSync(manifestPath, patched, "utf8");
    console.log("[stage-android-assets] добавлен REQUEST_INSTALL_PACKAGES в AndroidManifest.xml");
  }
}

// 4. Гейт: index.html ссылается ровно на те чанки, что лежат в assets/.
const html = fs.readFileSync(path.join(assetsDir, "index.html"), "utf8");
const refs = [...html.matchAll(/assets\/([A-Za-z0-9_.-]+\.(?:js|css))/g)].map((m) => m[1]);
const missing = [...new Set(refs)].filter(
  (name) => !fs.existsSync(path.join(assetsDir, "assets", name)),
);
if (missing.length > 0) {
  fail(`index.html ссылается на отсутствующие файлы: ${missing.join(", ")}`);
}

console.log(
  `[stage-android-assets] готово: assets=${countFiles(path.join(assetsDir, "assets"))} ` +
    `agents=${countFiles(path.join(assetsDir, "agents"))} ` +
    `ссылок index.html=${new Set(refs).size}`,
);
