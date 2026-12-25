#!/usr/bin/env node
// Канонический вход Android-сборки King Orch.
//
// ПРИЧИНА (измерено 03.12.2026, вопрос владельца «почему APK со старым гейтвеем?»):
// `cloud-routers-core` собирает строку версии шлюза как
// `<GATEWAY_HOST_VERSION>+<hash8 исходников gateway+core>` (crates/core/build.rs).
// Env задаёт ТОЛЬКО desktop-конвейер rust-build-toolkit (lib/gateway-build.cjs,
// вызывается из build.bat после бампа версии). `npx tauri android build` идёт
// мимо тулкита (gen/android/BuildTask.kt -> npm run tauri android ...), env не
// ставит ни один шаг проекта, поэтому build.rs падал на env!("CARGO_PKG_VERSION")
// крейта core = "0.1.9". На телефоне шлюз представлялся "0.1.9+beaa8c96":
// база не равна версии хоста (26.11.19), и отличить свежий шлюз от старого по
// версии невозможно — ровно то, на что указал владелец.
//
// ЧТО ДЕЛАЕТ ЭТОТ СКРИПТ (структурно, §00.2 — отказ должен стать невозможным):
//   1. Читает версию хоста из src-tauri/tauri.conf.json (SSOT, тот же файл, из
//      которого tauri берёт versionName) и ставит GATEWAY_HOST_VERSION в env
//      ДО запуска tauri: env наследуется цепочкой npm -> gradle -> cargo.
//   2. После сборки читает `libking_orch_lib.so` собранного ABI и проверяет
//      версию внутри крейта fail-closed: база ОБЯЗАНА равняться версии хоста,
//      hash8 ОБЯЗАН равняться hash'у ТЕКУЩИХ исходников gateway+core.
//      Несовпадение = exit 1 с точными цифрами; тихий APK с чужим шлюзом
//      больше не выпускается.
//   3. Напоминает, что APK содержит ТОЛЬКО последний собранный ABI (измерено:
//      сборка --target aarch64 даёт APK с lib/arm64-v8a/, следующая сборка
//      --target x86_64 перезаписывает тот же файл и оставляет lib/x86_64/).
//      Для телефона arm64-сборка обязана быть ПОСЛЕДНЕЙ.
//
// Запуск: node scripts/android-build.cjs --apk true --aab false --target aarch64
// Аргументы после имени скрипта пробрасываются в `tauri android build` как есть.

const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const root = path.resolve(__dirname, "..");
const tauriConfPath = path.join(root, "src-tauri", "tauri.conf.json");
const androidConfPath = path.join(root, "src-tauri", "tauri.android.conf.json");
const tauriPropertiesPath = path.join(root, "src-tauri", "gen", "android", "app", "tauri.properties");
const gatewayRoot = path.resolve(root, "..", "cross-app-plugins", "plugin-cloud-routers");
const jniLibsDir = path.join(root, "src-tauri", "gen", "android", "app", "src", "main", "jniLibs");

function fail(msg) {
  console.error(`[android-build] ОШИБКА: ${msg}`);
  process.exit(1);
}

function warn(msg) {
  console.warn(`[android-build] ВНИМАНИЕ: ${msg}`);
}

// ── Версия хоста: единственный источник — tauri.conf.json ──
function hostVersion() {
  if (!fs.existsSync(tauriConfPath)) fail(`не найден ${tauriConfPath}`);
  let conf;
  try {
    conf = JSON.parse(fs.readFileSync(tauriConfPath, "utf8"));
  } catch (e) {
    fail(`tauri.conf.json не парсится: ${e.message}`);
  }
  const v = conf && conf.version;
  if (typeof v !== "string" || !/^\d+\.\d+\.\d+/.test(v)) {
    fail(`в tauri.conf.json нет корректного поля version (получено: ${JSON.stringify(v)})`);
  }
  return v;
}

// ── versionCode: заморожен для Android-отката ──
// Android разрешает установку поверх только при after.versionCode >= before.
// Откат на старую versionName возможен ТОЛЬКО при равном versionCode (AOSP
// checkDowngrade). Поэтому versionCode задаётся явно в tauri.android.conf.json
// и не выводится из version. Проверка ниже — fail-closed: APK с другим
// versionCode не должен уйти в релиз.
function androidConfig() {
  if (!fs.existsSync(androidConfPath)) return {};
  try {
    return JSON.parse(fs.readFileSync(androidConfPath, "utf8"));
  } catch (e) {
    fail(`tauri.android.conf.json не парсится: ${e.message}`);
  }
}

function expectedVersionCode() {
  const conf = androidConfig();
  const explicit = conf && conf.bundle && conf.bundle.android
    ? conf.bundle.android.versionCode
    : undefined;
  if (Number.isInteger(explicit) && explicit > 0) return explicit;
  const m = hostVersion().match(/^(\d+)\.(\d+)\.(\d+)/);
  if (!m) fail(`не удалось вычислить versionCode из version=${hostVersion()}`);
  return Number(m[1]) * 1000000 + Number(m[2]) * 1000 + Number(m[3]);
}

/**
 * Проверить сгенерированный `tauri.properties` фактом.
 *
 * Tauri пишет versionName/versionCode в этот файл перед Gradle. Если versionCode
 * там не заморожен — APK соберётся с другим кодом, и откат сломается уже на
 * телефоне. Проверка идёт ДО публикации, а не после.
 */
function verifyTauriProperties({ required = true } = {}) {
  if (!fs.existsSync(tauriPropertiesPath)) {
    if (required) fail(`не найден ${tauriPropertiesPath} — Tauri не сгенерировал versionName/versionCode`);
    warn(`${tauriPropertiesPath} отсутствует — проверка versionCode пропущена (verify-only)`);
    return null;
  }
  const text = fs.readFileSync(tauriPropertiesPath, "utf8");
  const read = (key) => {
    const m = text.match(new RegExp(`^${key}=(.+)$`, "m"));
    return m ? m[1].trim() : null;
  };
  const actualName = read("tauri.android.versionName");
  const actualCode = Number(read("tauri.android.versionCode"));
  const wantName = hostVersion();
  const wantCode = expectedVersionCode();
  if (actualName !== wantName) {
    fail(
      `tauri.properties: versionName=${JSON.stringify(actualName)}, ожидался ${wantName}. ` +
        `Версия APK обязана совпадать с tauri.conf.json (latest.json ссылается на неё).`,
    );
  }
  if (actualCode !== wantCode) {
    fail(
      `tauri.properties: versionCode=${actualCode}, ожидался ${wantCode}. ` +
        `Для Android-отката versionCode заморожен в tauri.android.conf.json ` +
        `(bundle.android.versionCode); менять его нельзя.`,
    );
  }
  console.log(`[android-build] tauri.properties: versionName=${actualName}, versionCode=${actualCode} (OK)`);
  return { versionName: actualName, versionCode: actualCode };
}

// ── Точный повтор формулы crates/core/build.rs (FNV-1a 64) ──
// Сверено измерением: на рабочем дереве 03.12.2026 даёт 47c68637, и ровно эту
// строку отдаёт desktop-бинарь, собранный тулкитом (26.11.19+47c68637).
// Обновлено 11.12.2026 по SSOT build.rs: в формулу вошли assets (дашборд и
// relay-воркеры вкомпилированы include_str!) и пропуск скрытых файлов/каталогов
// (кэши .codemap и т.п. — не содержимое шлюза). Без этого копия в скрипте
// считала ДРУГОЙ хэш, и гейт отклонял каждый честно собранный APK
// (внутри eb5108f2, ожидалось 2f02d89e) — инцидент 11.12.2026.
const HASHED_DIRS = ["crates/gateway/assets", "crates/gateway/src", "crates/core/src"];
const HASHED_FILES = [
  "crates/gateway/Cargo.toml",
  "crates/core/Cargo.toml",
  "crates/core/build.rs",
];

function collectFiles(dir, out) {
  let entries;
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  entries.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  for (const e of entries) {
    // Как в build.rs: скрытые файлы/каталоги (.codemap и т.п.) не хэшируются.
    if (e.name.startsWith(".")) continue;
    const p = path.join(dir, e.name);
    if (e.isDirectory()) collectFiles(p, out);
    else if (e.isFile()) out.push(p);
  }
}

function gatewaySourcesHash() {
  const files = [];
  for (const d of HASHED_DIRS) collectFiles(path.join(gatewayRoot, d), files);
  for (const f of HASHED_FILES) {
    const p = path.join(gatewayRoot, f);
    if (fs.existsSync(p)) files.push(p);
  }
  // Rust сортирует итоговый Vec<PathBuf>; для ASCII-путей это сортировка строк.
  const rels = files
    .map((p) => path.relative(gatewayRoot, p).split(path.sep).join("/"))
    .sort();
  if (rels.length === 0) {
    fail(`не найдены исходники gateway в ${gatewayRoot} (ожидался plugin-cloud-routers)`);
  }
  let h = 0xcbf29ce484222325n;
  const PRIME = 0x100000001b3n;
  const MASK = (1n << 64n) - 1n;
  const feed = (buf) => {
    for (const b of buf) {
      h ^= BigInt(b);
      h = (h * PRIME) & MASK;
    }
  };
  for (const rel of rels) {
    feed(Buffer.from(rel, "utf8"));
    feed(fs.readFileSync(path.join(gatewayRoot, rel)));
  }
  return h.toString(16).padStart(16, "0").slice(0, 8);
}

// ── Чтение версии гейтвея из собранного .so ──
const TARGET_TO_ABI = {
  aarch64: "arm64-v8a",
  x86_64: "x86_64",
  armv7: "armeabi-v7a",
  i686: "x86",
};

function versionInSo(soPath) {
  const data = fs.readFileSync(soPath);
  const text = data.toString("latin1");
  const found = new Set();
  const re = /(\d+\.\d+\.\d+)\+([0-9a-f]{8})/g;
  let m;
  while ((m = re.exec(text)) !== null) found.add(`${m[1]}+${m[2]}`);
  return [...found];
}

function parseArgValue(args, name) {
  const i = args.indexOf(name);
  return i !== -1 && i + 1 < args.length ? args[i + 1] : null;
}

/** Ожидаемая строка версии встроенного шлюза: `<версия хоста>+<hash8 исходников>`. */
function expectedGatewayVersion() {
  return `${hostVersion()}+${gatewaySourcesHash()}`;
}

// ── Main ──
// `--verify-only` — только гейт по уже собранным .so, без запуска сборки.
// Нужен, чтобы проверять контракт дешево (и в тестах): полный сбор идёт минуты.
const verifyOnly = process.argv.includes("--verify-only");
const passthrough = process.argv.slice(2).filter((a) => a !== "--verify-only");

// Функции экспортируются для теста-стража: он проверяет реальную формулу и
// парсер версии, а не текст скрипта (иначе страж ловит косметику, не регресс).
if (require.main !== module) {
  // listZipEntryNames объявлена ниже через function declaration — хойстится,
  // поэтому доступна здесь и тестируется как настоящая реализация, а не текст.
  module.exports = {
    hostVersion,
    androidConfig,
    expectedVersionCode,
    verifyTauriProperties,
    gatewaySourcesHash,
    versionInSo,
    expectedGatewayVersion,
    listZipEntryNames,
    findSigningProperties,
  };
  return;
}

const version = hostVersion();
const expectedHash = gatewaySourcesHash();
const expected = `${version}+${expectedHash}`;

const target = parseArgValue(passthrough, "--target");
const abi = target ? TARGET_TO_ABI[target] : null;
if (target && !abi) {
  fail(`неизвестный --target ${target}; поддерживаются: ${Object.keys(TARGET_TO_ABI).join(", ")}`);
}
if (!target) {
  warn("--target не задан: universal-сборка обновит несколько ABI, проверка пойдёт по всем");
}

console.log(`[android-build] версия хоста: ${version}`);
console.log(`[android-build] ожидаемая версия шлюза: ${expected}`);
console.log(`[android-build] env GATEWAY_HOST_VERSION=${version}`);

// ── Release-подпись APK (Фаза 0) ──
// Единый приватный keystore вне git. Ищем signing.properties в env
// HYDRA_SIGNING_PROPERTIES, затем локально в gen/android, затем в общей
// папке apk_keys рядом с проектами (sibling docusaurus-starter). Пароли
// никогда не печатаем. Какой-либо источник креды обязателен fail-closed.
function findSigningProperties() {
  const candidates = [
    process.env.HYDRA_SIGNING_PROPERTIES,
    path.join(root, "src-tauri", "gen", "android", "signing.properties"),
    process.env.HYDRA_APK_KEYS_DIR
      ? path.join(process.env.HYDRA_APK_KEYS_DIR, "signing.properties")
      : null,
    path.resolve(
      root,
      "..",
      "docusaurus-starter",
      "docs",
      "Sega Mega Note",
      "Моя картотека",
      "software",
      "настройки",
      "apk_keys",
      "signing.properties",
    ),
  ].filter((p) => typeof p === "string" && p.length > 0);
  return candidates.find((p) => fs.existsSync(p)) || null;
}

function resolveSigningEnv() {
  const envCreds = ["HYDRA_KEYSTORE", "HYDRA_KEYSTORE_PASSWORD", "HYDRA_KEY_ALIAS", "HYDRA_KEY_PASSWORD"]
    .every((k) => typeof process.env[k] === "string" && process.env[k].length > 0);
  const propsPath = findSigningProperties();
  if (!envCreds && !propsPath) {
    fail(
      "не найдены креды release-подписи: задайте HYDRA_SIGNING_PROPERTIES " +
        "(signing.properties с keystore/storepass/alias/keypass) или env " +
        "HYDRA_KEYSTORE/HYDRA_KEYSTORE_PASSWORD/HYDRA_KEY_ALIAS/HYDRA_KEY_PASSWORD",
    );
  }
  return propsPath ? { HYDRA_SIGNING_PROPERTIES: propsPath } : {};
}

if (!verifyOnly) {
  const signingEnv = resolveSigningEnv();
  console.log(
    `[android-build] подпись APK: ${signingEnv.HYDRA_SIGNING_PROPERTIES ?? "env HYDRA_*"}`,
  );
  const env = { ...process.env, GATEWAY_HOST_VERSION: version, ...signingEnv };
  const res = spawnSync("npx", ["tauri", "android", "build", ...passthrough], {
    cwd: root,
    env,
    stdio: "inherit",
    shell: true,
  });
  if (res.error) fail(`не удалось запустить tauri android build: ${res.error.message}`);
  if (res.status !== 0) fail(`tauri android build завершился с кодом ${res.status}`);
} else {
  console.log("[android-build] режим --verify-only: сборка не запускается");
}

// ── Fail-closed проверка versionName/versionCode, которые получил Gradle ──
verifyTauriProperties({ required: !verifyOnly });

// ── Fail-closed проверка собранных .so ──
const abisToCheck = abi ? [abi] : Object.values(TARGET_TO_ABI);
const checked = [];
let checkedAny = false;

for (const a of abisToCheck) {
  const soPath = path.join(jniLibsDir, a, "libking_orch_lib.so");
  if (!fs.existsSync(soPath)) {
    if (abi) fail(`${soPath} не существует после сборки — ABI ${a} не собран`);
    continue;
  }
  checkedAny = true;
  const versions = versionInSo(soPath);
  if (versions.length === 0) {
    fail(
      `${soPath}: строка версии шлюза не найдена. Встроенный шлюз не попал в сборку ` +
        `(см. зависимость cloud-routers-gateway в plugin-cloud-routers Cargo.toml).`,
    );
  }
  if (versions.length > 1) {
    fail(`${soPath}: несколько разных версий шлюза в одном .so: ${versions.join(", ")}`);
  }
  const actual = versions[0];
  checked.push({ abi: a, actual, ok: actual === expected });
}

if (!checkedAny) fail("ни один libking_orch_lib.so не найден — сборка не произвела нативных библиотек");

const bad = checked.filter((c) => !c.ok);
if (bad.length > 0) {
  const lines = bad
    .map((c) => `  ABI ${c.abi}: внутри ${c.actual}, ожидалось ${expected}`)
    .join("\n");
  fail(
    `версия шлюза в APK не соответствует текущим исходникам:\n${lines}\n` +
      `Если база не ${version} — сборка шла мимо этого скрипта или env не дошёл до cargo ` +
      `(Gradle daemon). Если hash не ${expectedHash} — исходники gateway правились во время ` +
      `сборки; пересоберите после завершения правок.`,
  );
}

for (const c of checked) {
  const staleNote = c.ok ? "OK" : "!!!";
  console.log(`[android-build] ${staleNote} ${c.abi}: ${c.actual}`);
}

// Имена файлов в zip/APK. `unzip` есть не на каждой Windows-машине
// (spawnSync unzip ENOENT обрушивал гейт уже ПОСЛЕ успешной сборки APK),
// поэтому читаем центральный каталог ZIP сами — без внешних утилит.
function listZipEntryNames(zipPath) {
  const fd = fs.openSync(zipPath, "r");
  try {
    const size = fs.fstatSync(fd).size;
    const tailSize = Math.min(size, 22 + 0xffff);
    const tail = Buffer.alloc(tailSize);
    fs.readSync(fd, tail, 0, tailSize, size - tailSize);
    let eocd = -1;
    for (let i = tail.length - 22; i >= 0; i--) {
      if (tail.readUInt32LE(i) === 0x06054b50) {
        eocd = i;
        break;
      }
    }
    if (eocd < 0) throw new Error("EOCD не найден — файл не является zip");
    const count = tail.readUInt16LE(eocd + 10);
    const cdSize = tail.readUInt32LE(eocd + 12);
    const cdOffset = tail.readUInt32LE(eocd + 16);
    if (count === 0xffff || cdSize === 0xffffffff || cdOffset === 0xffffffff) {
      throw new Error("zip64 не поддерживается");
    }
    const cd = Buffer.alloc(cdSize);
    fs.readSync(fd, cd, 0, cdSize, cdOffset);
    const names = [];
    let p = 0;
    for (let i = 0; i < count; i++) {
      if (p + 46 > cd.length || cd.readUInt32LE(p) !== 0x02014b50) {
        throw new Error(`битая запись центрального каталога #${i}`);
      }
      const nameLen = cd.readUInt16LE(p + 28);
      const extraLen = cd.readUInt16LE(p + 30);
      const commentLen = cd.readUInt16LE(p + 32);
      names.push(cd.toString("utf8", p + 46, p + 46 + nameLen));
      p += 46 + nameLen + extraLen + commentLen;
    }
    return names;
  } finally {
    fs.closeSync(fd);
  }
}

// APK содержит ТОЛЬКО последний собранный ABI: universal-флейвор собирает
// jniLibs, оставшиеся от текущего запуска. Измерено 03.12.2026: сборка
// --target aarch64 дала APK с lib/arm64-v8a/; последующая --target x86_64
// перезаписала тот же app-universal-release-unsigned.apk и оставила в нём
// ровно один lib/x86_64/. Поэтому для телефона arm64-сборка должна быть
// ПОСЛЕДНЕЙ, иначе в APK не будет нужного ABI.
if (abi) {
  const outDir = path.join(
    root,
    "src-tauri",
    "gen",
    "android",
    "app",
    "build",
    "outputs",
    "apk",
    "universal",
    "release",
  );
  // С signingConfig AGP кладёт подписанный APK как app-universal-release.apk,
  // без него — ...-unsigned.apk. Проверяем тот, что реально собрался.
  const apk = [path.join(outDir, "app-universal-release.apk"), path.join(outDir, "app-universal-release-unsigned.apk")]
    .find((p) => fs.existsSync(p));
  if (apk) {
    let entries;
    try {
      entries = listZipEntryNames(apk);
    } catch (e) {
      // fail() завершает процесс (exit 1) — релиз падает с внятным текстом,
      // как и раньше при ENOENT, но теперь без внешних утилит.
      fail(`не удалось прочитать APK ${apk}: ${e.message}`);
    }
    const names = entries.filter((n) => n.startsWith("lib/") && n.endsWith(".so"));
    const abisInApk = [...new Set(names.map((n) => n.split("/")[1]))];
    if (!abisInApk.includes(abi)) {
      fail(
        `в собранном APK нет слайса ${abi} (есть: ${abisInApk.join(", ") || "нет .so"}). ` +
          `APK не запустится на устройстве этого ABI.`,
      );
    }
    // Плагин каналов Hydra обязан ехать в APK: иначе JS-панель покажет каналы,
    // а нативные движки/мост будут отсутствовать (fail-closed, не молча).
    const requiredPluginLibs = [
      "libproxy_jni.so",
      "libmihomo.so",
      "libhev-socks5-tunnel.so",
      "libbyedpi.so",
    ];
    const abiPrefix = `lib/${abi}/`;
    const missing = requiredPluginLibs.filter((n) => !names.includes(abiPrefix + n));
    if (missing.length > 0) {
      fail(`в APK нет нативных библиотек plugin-proxy-channels: ${missing.join(", ")}`);
    }
  }
}

console.log(`[android-build] ГЕЙТ ПРОЙДЕН: шлюз в APK = ${expected}`);
