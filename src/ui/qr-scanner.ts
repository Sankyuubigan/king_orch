/**
 * Сканирование QR камерой телефона (03.12.2026, запрос владельца:
 * «на андроиде добавить кнопку, чтобы открывалась камера для сканирования
 * QR — чтобы вручную ссылку не вставлять»).
 *
 * ПОЧЕМУ СИСТЕМНЫЙ ФОТОАППАРАТ, А НЕ ЖИВОЙ ВИДОИСКАТЕЛЬ (`getUserMedia`):
 * `getUserMedia` на Android требует `android.permission.CAMERA` в манифесте,
 * а `src-tauri/gen/**` — gitignored артефакт сборки (`.gitignore:18`; в git
 * попадают только `MainActivity.kt` и `build.gradle.kts` через `!`-исключения).
 * Правка манифеста молча терялась бы на чистом клоне. Штатный же путь Tauri
 * уже работает: `RustWebChromeClient.kt:319` при `isCaptureEnabled` и
 * `acceptTypes == "image/*"` вызывает `ACTION_IMAGE_CAPTURE`, а
 * `isMediaCaptureSupported` (:344) возвращает true, если CAMERA в манифесте
 * НЕ объявлена — то есть системная камера доступна без единого разрешения.
 *
 * Контракт: функция НИКОГДА не бросает. Отмена пользователем, «QR не найден»
 * и реальная ошибка различаются явно (ScanResult) — иначе UI врал бы
 * «не удалось распознать» на закрытую камеру.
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
 * Открыть камеру и распознать QR. Пользователь может вместо снимка выбрать
 * готовое фото из галереи — input остаётся обычным выборочным файлом.
 */
export async function scanQrFromCamera(): Promise<ScanResult> {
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
