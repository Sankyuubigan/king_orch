import { showToast } from "../ui";
import { trackError } from "../telemetry";
import { isMobilePlatform } from "../services";
import { shareTextFile } from "@my-tauri-plugins/plugin-logs";

/// Собирает Markdown-представление переписки (общий формат «Копировать в буфер»).
export function buildSessionMarkdown(title: string, messages: any[]): string {
  let out = `# ${title}\n\n`;
  for (const msg of messages) {
    if (!msg || msg.type !== "message") continue;
    const content = (msg.content ?? "").trim();
    if (!content) continue;
    let role = "Ассистент";
    if (msg.author === "user") role = "Пользователь";
    else if (msg.author === "system") role = "Система";
    else if (msg.author) role = String(msg.author_name ?? msg.author);
    out += `### ${role}\n\n${content}\n\n`;
  }
  return out.trim() + "\n";
}

/// Имя файла переписки из заголовка сессии: срез управляющих/путевых символов,
/// чтобы `File` не создал файл с именем, ломающим ФС и вставку в другие apps.
export function sessionMarkdownFileName(title: string): string {
  const clean = (title ?? "").replace(/[\\/:*?"<>|\u0000-\u001f]/g, " ").replace(/\s+/g, " ").trim();
  const base = (clean || "Переписка").slice(0, 80);
  return `${base}.md`;
}

/** Результат доставки переписки пользователю — для честных тостов/тестов. */
export type SessionCopyDelivery = "file" | "share" | "text";

/**
 * Делит готовый Markdown-переписку файлом:
 * - desktop: `navigator.clipboard.write([ClipboardItem])` — File + text/plain
 *   в одной записи: пункт назначения сам выбирает, что вставить;
 * - Android WebView ClipboardItem не поддерживает, а Web Share для файлов
 *   там недоступен (`canShare({files}) === false`, доказано 11.12.2026) →
 *   нативный примитив плагина логов `shareTextFile` (системный share-sheet,
 *   тот же путь, что у «Поделиться логами»);
 * - иначе честный fallback обычным текстом (тост называет это текстом, а не файлом).
 */
async function deliverSessionMarkdown(title: string, md: string): Promise<SessionCopyDelivery> {
  const file = new File([md], sessionMarkdownFileName(title), {
    type: "text/markdown;charset=utf-8",
  });

  const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
  const canWriteFile =
    typeof ClipboardItem !== "undefined" &&
    typeof clipboard?.write === "function" &&
    !isMobilePlatform();
  if (canWriteFile) {
    await clipboard!.write([
      new ClipboardItem({
        [file.type]: file,
        "text/plain": new Blob([md], { type: "text/plain" }),
      }),
    ]);
    return "file";
  }

  if (isMobilePlatform()) {
    // Нативный путь плагина: пишет файл в кэш и открывает ACTION_SEND chooser.
    // Отказ команды (не-Android/нет приложений) — честно наверх, не молча в текст:
    // вызывающий тост обязан назвать реальность.
    await shareTextFile(md, file.name, file.type);
    return "share";
  }

  await navigator.clipboard.writeText(md);
  return "text";
}

/// Копирует переписку в буфер обмена файлом Markdown (см. deliverSessionMarkdown).
/// `messages` на месте вызова уже готовы (загрузка с диска или живой стейт).
export async function copyMarkdownToClipboard(title: string, messages: any[]): Promise<void> {
  try {
    const md = buildSessionMarkdown(title, messages);
    const delivery = await deliverSessionMarkdown(title, md);
    if (delivery === "file") {
      showToast("Переписка скопирована в буфер как файл .md", "success");
    } else if (delivery === "share") {
      showToast("Переписка отправлена через шаринг файлом .md", "success");
    } else {
      showToast("Переписка скопирована в буфер текстом (файл в буфер на этой платформе недоступен)", "success");
    }
  } catch (err) {
    showToast(`Ошибка: ${err}`, "error");
    void trackError("sessionClipboard.copy", err);
    throw err;
  }
}
