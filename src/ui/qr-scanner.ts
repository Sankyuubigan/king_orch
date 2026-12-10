/**
 * Сканирование QR камерой телефона (03.12.2026, запрос владельца:
 * «на андроиде добавить кнопку, чтобы открывалась камера для сканирования
 * QR — чтобы вручную ссылку не вставлять»; автоскан добавлен 11.12.2026:
 * «чтобы автоматом подхватывал, если камера видит куар»).
 *
 * ДВА ПУТИ, ОДИН КОНТРАКТ (`ScanResult`):
 * 1. ЖИВОЙ ВИДОИСКАТЕЛЬ (основной, 11.12.2026): `getUserMedia`
 *    (facingMode=environment) → оверлей с видео → каждый кадр в canvas →
 *    существующее ядро `decodeImageData` (jsQR). Срабатывает САМО, когда
 *    камера видит QR: снимок и затвор не нужны. Требует
 *    `android.permission.CAMERA` в манифесте: он приходит через
 *    `manifestPlaceholders["cameraPermission"]` ОТСЛЕЖИВАЕМОГО
 *    `build.gradle.kts` (сам манифест в gitignored `gen/**` — механизм тот
 *    же, что у `usesCleartextTraffic`, переживает перегенерацию gen/).
 * 2. СИСТЕМНЫЙ ФОТОАППАРАТ (откат): штатный путь Tauri —
 *    `RustWebChromeClient.kt` при `isCaptureEnabled` и
 *    `acceptTypes == "image/*"` вызывает `ACTION_IMAGE_CAPTURE`;
 *    `isMediaCaptureSupported` возвращает true, если CAMERA в манифесте
 *    НЕ объявлена — то есть снимок работает и без разрешения. Сюда
 *    падаем, когда `getUserMedia` недоступен/отклонён (нет камеры,
 *    отказ в разрешении, WebView без mediaDevices).
 *
 * Контракт: функция НИКОГДА не бросает. Отмена пользователем, «QR не найден»
 * и реальная ошибка различаются явно (ScanResult) — иначе UI врал бы
 * «не удалось распознать» на закрытую камеру. Второй путь импорта не
 * появляется: контроллер получает тот же ScanResult и тем же путём зовёт
 * `import_profile_from_qr`.
 */

import jsQR from "jsqr";

export type ScanResult =
  | { kind: "ok"; text: string }
  | { kind: "cancelled" }
  | { kind: "no-qr" }
  | { kind: "error"; message: string };

/** Кадры для повторной попытки: большой → средний. Меньше 900 px QR уже не читается. */
const FRAME_SIDES = [1600, 900] as const;

/**
 * Скрытый input, открывающий системную камеру.
 *
 * `capture="environment"` — задняя камера: сканируют экран ПК, а не себя.
 * Элемент обязан побывать в DOM: часть WebView игнорирует `click()` у
 * отсоединённого input.
 */
export function createCameraInput(): HTMLInputElement {
  const input = document.createElement("input");
  input.type = "file";
  input.accept = "image/*";
  input.setAttribute("capture", "environment");
  input.style.display = "none";
  input.setAttribute("aria-hidden", "true");
  return input;
}

/**
 * Чистое ядро: RGBA-пиксели → текст QR или null. Без DOM — поэтому
 * проверяется тестом на реальном jsQR, а не на моках.
 */
export function decodeImageData(
  data: Uint8ClampedArray,
  width: number,
  height: number,
): string | null {
  if (width <= 0 || height <= 0) return null;
  if (data.length < width * height * 4) return null;
  // invertFirst: QR на тёмном фоне (тёмная тема ПК) — частый случай сканирования с экрана.
  const found = jsQR(data, width, height, { inversionAttempts: "attemptBoth" });
  const text = found?.data?.trim();
  return text ? text : null;
}

/** Файл (снимок камеры) → картинка. Через object-URL, а не FileReader: не копирует мегабайты в base64. */
async function loadImage(file: File): Promise<HTMLImageElement> {
  const url = URL.createObjectURL(file);
  try {
    const img = new Image();
    img.src = url;
    await img.decode();
    return img;
  } finally {
    // revoke после decode безопасен: пиксели уже в движке картинки.
    URL.revokeObjectURL(url);
  }
}

/** Отрисовать картинку в canvas с ужатием до maxSide и вернуть пиксели. */
function rasterize(
  img: HTMLImageElement,
  maxSide: number,
): { data: Uint8ClampedArray; width: number; height: number } | null {
  const longest = Math.max(img.naturalWidth, img.naturalHeight);
  if (longest <= 0) return null;
  const scale = longest > maxSide ? maxSide / longest : 1;
  const width = Math.max(1, Math.round(img.naturalWidth * scale));
  const height = Math.max(1, Math.round(img.naturalHeight * scale));

  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) return null;
  ctx.drawImage(img, 0, 0, width, height);
  return { data: ctx.getImageData(0, 0, width, height).data, width, height };
}

/**
 * Снимок → текст QR. Крупный кадр пробуется первым (точность), затем
 * ужатый (скорость): телефон отдаёт 12-мегапиксельные JPEG, и полный
 * проход jsQR по ним занимает секунды.
 */
export async function decodeQrFromFile(file: File): Promise<string | null> {
  const img = await loadImage(file);
  for (const side of FRAME_SIDES) {
    const frame = rasterize(img, side);
    if (!frame) continue;
    const text = decodeImageData(frame.data, frame.width, frame.height);
    if (text) return text;
  }
  return null;
}

/**
 * Живой автоскан: видоискатель + непрерывный декод кадров.
 *
 * Возвращает null, когда живой путь недоступен (нет `mediaDevices`,
 * отказ в разрешении, нет камеры) — вызывающий тогда откатывается на
 * снимок системной камерой: отказ живого пути не равен отказу сканера.
 * Успех/отмена/таймаут — `ScanResult` как у остальных путей.
 *
 * Стоп треков и снятие оверлея — в `finally` при ЛЮБОМ исходе: камера
 * не должна висеть после скана (индикатор камеры у юзера + батарея).
 */
const LIVE_SCAN_TIMEOUT_MS = 60_000;
const LIVE_DECODE_INTERVAL_MS = 250;

async function scanQrLive(): Promise<ScanResult | null> {
  const mediaDevices = navigator.mediaDevices;
  if (!mediaDevices?.getUserMedia) return null;
  let stream: MediaStream;
  try {
    stream = await mediaDevices.getUserMedia({
      video: { facingMode: "environment" },
      audio: false,
    });
  } catch {
    // Нет разрешения / нет камеры / WebView отказал — это не ошибка скана,
    // а сигнал откатиться на системный снимок.
    return null;
  }

  const video = document.createElement("video");
  video.playsInline = true;
  video.muted = true;
  video.style.cssText =
    "position:fixed;inset:0;width:100%;height:100%;object-fit:cover;background:#000;z-index:9998";
  const hint = document.createElement("div");
  hint.textContent = "Наведите камеру на QR-код…";
  hint.style.cssText =
    "position:fixed;left:50%;top:24px;transform:translateX(-50%);" +
    "background:rgba(0,0,0,.65);color:#fff;padding:8px 16px;border-radius:999px;" +
    "font-size:14px;z-index:9999;pointer-events:none";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.textContent = "Отмена";
  cancelBtn.style.cssText =
    "position:fixed;left:50%;bottom:32px;transform:translateX(-50%);" +
    "background:rgba(0,0,0,.65);color:#fff;border:1px solid rgba(255,255,255,.4);" +
    "padding:10px 24px;border-radius:999px;font-size:15px;z-index:9999";
  document.body.append(video, hint, cancelBtn);
  video.srcObject = stream;

  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) {
    for (const track of stream.getTracks()) track.stop();
    video.remove();
    hint.remove();
    cancelBtn.remove();
    return null;
  }

  try {
    await video.play();
  } catch {
    // Автоплей видео в WebView может отклониться — поток при этом жив,
    // кадры продолжать декодировать бесполезно без рендера.
    for (const track of stream.getTracks()) track.stop();
    video.remove();
    hint.remove();
    cancelBtn.remove();
    return null;
  }

  return await new Promise<ScanResult>((resolve) => {
    let settled = false;
    let timer = 0;
    let timeout = 0;
    const settle = (result: ScanResult) => {
      if (settled) return;
      settled = true;
      window.clearInterval(timer);
      window.clearTimeout(timeout);
      cancelBtn.removeEventListener("click", onCancel);
      resolve(result);
    };
    const onCancel = () => settle({ kind: "cancelled" });
    cancelBtn.addEventListener("click", onCancel);

    const decodeFrame = () => {
      if (settled) return;
      if (video.readyState < 2 || video.videoWidth <= 0 || video.videoHeight <= 0) return;
      const longest = Math.max(video.videoWidth, video.videoHeight);
      const scale = longest > FRAME_SIDES[0] ? FRAME_SIDES[0] / longest : 1;
      canvas.width = Math.max(1, Math.round(video.videoWidth * scale));
      canvas.height = Math.max(1, Math.round(video.videoHeight * scale));
      ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
      let pixels: ImageData;
      try {
        pixels = ctx.getImageData(0, 0, canvas.width, canvas.height);
      } catch {
        return;
      }
      const text = decodeImageData(pixels.data, pixels.width, pixels.height);
      if (text) settle({ kind: "ok", text });
    };
    timer = window.setInterval(decodeFrame, LIVE_DECODE_INTERVAL_MS);
    timeout = window.setTimeout(() => settle({ kind: "no-qr" }), LIVE_SCAN_TIMEOUT_MS);
    decodeFrame();
  }).finally(() => {
    for (const track of stream.getTracks()) track.stop();
    video.remove();
    hint.remove();
    cancelBtn.remove();
  });
}

/**
 * Открыть камеру и распознать QR.
 *
 * Сначала живой видоискатель: QR подхватывается сам, без снимка. Если
 * живой путь недоступен — откат на системный снимок (пользователь может
 * вместо снимка выбрать готовое фото из галереи — input остаётся обычным
 * выборочным файлом).
 */
export async function scanQrFromCamera(): Promise<ScanResult> {
  try {
    const live = await scanQrLive();
    if (live) return live;
  } catch {
    // scanQrLive не бросает по контракту; подстраховка — как недоступность
    // живого пути, а не ошибка для юзера.
  }
  return scanQrFromPhoto();
}

async function scanQrFromPhoto(): Promise<ScanResult> {
  const input = createCameraInput();
  const picked = new Promise<File | null>((resolve) => {
    let settled = false;
    const settle = (file: File | null) => {
      if (settled) return;
      settled = true;
      resolve(file);
    };
    input.addEventListener("change", () => settle(input.files?.[0] ?? null), { once: true });
    // Chromium отдаёт `cancel`, когда пользователь закрыл камеру/пикер без выбора.
    input.addEventListener("cancel", () => settle(null), { once: true });
    // Подстраховка: WebView без события `cancel` вернёт фокус без `change`.
    window.addEventListener(
      "focus",
      () => {
        window.setTimeout(() => settle(input.files?.[0] ?? null), 700);
      },
      { once: true },
    );
  });

  document.body.appendChild(input);
  try {
    input.click();
    const file = await picked;
    if (!file) return { kind: "cancelled" };
    let text: string | null;
    try {
      text = await decodeQrFromFile(file);
    } catch (e) {
      return { kind: "error", message: e instanceof Error ? e.message : String(e) };
    }
    return text ? { kind: "ok", text } : { kind: "no-qr" };
  } finally {
    input.remove();
  }
}
