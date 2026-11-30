import { invoke } from "@tauri-apps/api/core";

// Кэш tokenizer.json по id (Promise со строкой JSON) — скачивается один раз
// за сессию; при ошибке сети запись удаляется, следующий вызов ретраит.
const jsonCache = new Map<string, Promise<string>>();

/**
 * Скачивает tokenizer.json модели с HuggingFace — тот же источник, что
 * использовал AutoTokenizer из удалённого @huggingface/transformers (PRP A5).
 */
async function loadTokenizerJson(tokenizerId: string): Promise<string> {
    if (!jsonCache.has(tokenizerId)) {
        const url = `https://huggingface.co/${tokenizerId}/resolve/main/tokenizer.json`;
        jsonCache.set(
            tokenizerId,
            fetch(url).then(async (res) => {
                if (!res.ok) {
                    jsonCache.delete(tokenizerId);
                    throw new Error(`HuggingFace ${res.status}: ${url}`);
                }
                return res.text();
            })
        );
    }
    return jsonCache.get(tokenizerId)!;
}

/**
 * Глобальный сервис подсчета токенов во фронтенде (Live preview).
 * Энкод — в Rust (tokenizers-крейт, команда count_tokens; PRP 261128_0153 A5:
 * удаление @huggingface/transformers = −21 МБ dist/, без onnxruntime-WASM).
 */
export async function countTokens(text: string, tokenizerId: string): Promise<number> {
    if (!text) return 0;
    try {
        const tokenizerJson = await loadTokenizerJson(tokenizerId);
        const tokens = await invoke<number>("count_tokens", {
            tokenizerId,
            tokenizerJson,
            text,
        });
        return tokens;
    } catch (e) {
        console.warn("Ошибка токенайзера, используется резервный подсчет:", e);
        // Резервный неточный алгоритм, если нет интернета
        return Math.ceil(text.length / 3.7);
    }
}
