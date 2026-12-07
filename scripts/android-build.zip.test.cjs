#!/usr/bin/env node
// Тест листинга APK/ZIP в scripts/android-build.cjs (гейт ABI после сборки).
//
// ПРИЧИНА (инцидент, лог владельца): финальный шаг релиза вызывал
//   execFileSync("unzip", ["-Z1", apk])
// На чистой Windows `unzip` в PATH отсутствует -> `spawnSync unzip ENOENT` ->
// `[ERROR] Release failed.` уже ПОСЛЕ успешной сборки APK. Владелец оставался без APK.
// Фикс: читаем центральный каталог ZIP сами (APK — обычный ZIP), без внешних утилит.
//
// Тест проверяет РЕАЛЬНУЮ реализацию (require модуля), а не текст скрипта.
// Запуск: node scripts/android-build.zip.test.cjs

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { execFileSync } = require("node:child_process");

const { listZipEntryNames } = require("./android-build.cjs");

const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "android-build-zip-test-"));
let failed = 0;
let passed = 0;

function check(name, fn) {
  try {
    fn();
    passed++;
    console.log(`  OK  ${name}`);
  } catch (e) {
    failed++;
    console.error(`  FAIL ${name}: ${e.message}`);
  }
}

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

function assertEqual(actual, expected, what) {
  const a = JSON.stringify(actual);
  const b = JSON.stringify(expected);
  if (a !== b) throw new Error(`${what}: получено ${a}, ожидалось ${b}`);
}

// ── Минимальный конструктор ZIP (stored, без сжатия) ──
const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (const byte of buf) c = CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

/** Собирает валидный ZIP из [{name, data}] — реальный формат, читается любым распаковщиком. */
function buildZip(entries) {
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const e of entries) {
    const nameBuf = Buffer.from(e.name, "utf8");
    const data = Buffer.from(e.data || "");
    const crc = crc32(data);

    const local = Buffer.alloc(30 + nameBuf.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0, 6);
    local.writeUInt16LE(0, 8); // stored
    local.writeUInt16LE(0, 10);
    local.writeUInt16LE(0, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    local.writeUInt16LE(0, 28);
    nameBuf.copy(local, 30);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0, 8);
    central.writeUInt16LE(0, 10);
    central.writeUInt16LE(0, 12);
    central.writeUInt16LE(0, 14);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(data.length, 20);
    central.writeUInt32LE(data.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt16LE(0, 30);
    central.writeUInt16LE(0, 32);
    central.writeUInt16LE(0, 34);
    central.writeUInt16LE(0, 36);
    central.writeUInt32LE(0, 38);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);

    locals.push(local, data);
    centrals.push(central);
    offset += local.length + data.length;
  }
  const cd = Buffer.concat(centrals);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cd.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);
  return Buffer.concat([...locals, cd, eocd]);
}

function writeTmp(name, buf) {
  const p = path.join(tmpDir, name);
  fs.writeFileSync(p, buf);
  return p;
}

console.log("[test] listZipEntryNames (APK = ZIP)");

// 1. Корректный APK-подобный архив: имена и порядок совпадают с `unzip -Z1`.
check("корректный архив: полный список имён и порядок", () => {
  const entries = [
    { name: "AndroidManifest.xml", data: "<manifest/>" },
    { name: "lib/arm64-v8a/libking_orch_lib.so", data: "\x7fELF-so" },
    { name: "assets/public/index.html", data: "<html/>" },
    { name: "classes.dex", data: "dex\n035" },
  ];
  const p = writeTmp("valid.apk", buildZip(entries));
  const names = listZipEntryNames(p);
  assertEqual(
    names,
    entries.map((e) => e.name),
    "список записей",
  );
});

// 2. Пустой архив (только EOCD): пустой массив, а не падение.
check("пустой архив -> []", () => {
  const p = writeTmp("empty.zip", buildZip([]));
  assertEqual(listZipEntryNames(p), [], "список записей");
});

// 3. Не-ZIP (битый файл): внятная ошибка, процесс не падает.
check("битый файл -> ошибка 'EOCD не найден'", () => {
  const p = writeTmp("broken.zip", Buffer.from("это не zip вообще, просто текст\n".repeat(20)));
  let err = null;
  try {
    listZipEntryNames(p);
  } catch (e) {
    err = e;
  }
  assert(err !== null, "ожидалась ошибка, но парсер вернул результат");
  assert(/EOCD не найден/.test(err.message), `текст ошибки: ${err && err.message}`);
});

// 4. Обрезанный архив: EOCD указывает за пределы файла -> внятная ошибка.
check("обрезанный архив -> ошибка без падения процесса", () => {
  const full = buildZip([{ name: "a.txt", data: "12345" }]);
  const p = writeTmp("truncated.zip", full.subarray(0, 40));
  let err = null;
  try {
    listZipEntryNames(p);
  } catch (e) {
    err = e;
  }
  assert(err !== null, "ожидалась ошибка на обрезанном архиве");
});

// 5. Регресс-доказательство: СТАРАЯ реализация (unzip -Z1) падает на Windows.
//    Если unzip всё-таки есть в PATH — фиксируем, что он отработал, и помечаем
//    как «не воспроизводится на этой машине» (без ложного успеха).
check("старый код (unzip -Z1): воспроизводится ENOENT либо unzip доступен", () => {
  const p = writeTmp("old-path.zip", buildZip([{ name: "lib/x86_64/libfoo.so", data: "so" }]));
  let err = null;
  let out = null;
  try {
    out = execFileSync("unzip", ["-Z1", p], { encoding: "latin1" });
  } catch (e) {
    err = e;
  }
  if (err) {
    console.log(`       старый путь упал как у владельца: ${err.code || err.message}`);
    assert(err.code === "ENOENT", `ожидался ENOENT, получено ${err.code || err.message}`);
  } else {
    console.log(`       unzip доступен в PATH, вывод: ${JSON.stringify(out.trim())} (ENOENT не воспроизводится)`);
  }
});

// 6. ЭКВИВАЛЕНТНОСТЬ: наш парсер даёт ровно тот же список, что `unzip -Z1`.
//    Это и есть доказательство «смысл проверки сохранён».
check("список совпадает с `unzip -Z1` байт-в-байт", () => {
  const entries = [
    { name: "AndroidManifest.xml", data: "m" },
    { name: "lib/arm64-v8a/libking_orch_lib.so", data: "so1" },
    { name: "lib/x86_64/libking_orch_lib.so", data: "so2" },
    { name: "resources.arsc", data: "r" },
  ];
  const p = writeTmp("equiv.apk", buildZip(entries));
  const ours = listZipEntryNames(p);
  let reference;
  try {
    reference = execFileSync("unzip", ["-Z1", p], { encoding: "utf8" })
      .split(/\r?\n/)
      .filter((n) => n.length > 0);
  } catch (e) {
    console.log(`       unzip недоступен (${e.code || e.message}) — сверка эквивалентности пропущена`);
    return;
  }
  assertEqual(ours, reference, "наш парсер vs unzip -Z1");
});

fs.rmSync(tmpDir, { recursive: true, force: true });

console.log(`\n[test] итог: ${passed} OK, ${failed} FAIL`);
process.exit(failed === 0 ? 0 : 1);
