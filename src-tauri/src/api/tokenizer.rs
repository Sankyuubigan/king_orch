//! Команда `count_tokens` (PRP 261128_0153 A5): энкод tokenizer.json в Rust —
//! замена фронтенд-пакета @huggingface/transformers (onnxruntime-WASM, −21 МБ
//! dist/). Крейт `tokenizers` с pure-Rust regex-фичей `fancy-regex` (без
//! C-депов onig/esaxx — Android-сборка и D8050-класс этой машины не задеваются;
//! та же реализация, что у WASM-сборки tokenizers в браузере).
//!
//! tokenizer.json скачивает фронтенд (TokenizerService, кэш per tokenizer_id)
//! и передаёт сюда строкой; бэкенд кэширует распарсенный Tokenizer.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

fn tokenizer_cache() -> &'static Mutex<HashMap<String, tokenizers::Tokenizer>> {
    static CACHE: OnceLock<Mutex<HashMap<String, tokenizers::Tokenizer>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Число токенов `text` по tokenizer.json (add_special_tokens=false —
/// паритет прежнему JS-вызову `encode(text, { add_special_tokens: false })`).
#[tauri::command]
pub fn count_tokens(
    tokenizer_id: String,
    tokenizer_json: String,
    text: String,
) -> Result<u64, String> {
    let mut cache = tokenizer_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tokenizer = match cache.get(&tokenizer_id) {
        Some(t) => t,
        None => {
            let t = tokenizers::Tokenizer::from_bytes(tokenizer_json.as_bytes())
                .map_err(|e| format!("tokenizer.json «{}»: {}", tokenizer_id, e))?;
            cache.insert(tokenizer_id.clone(), t);
            cache
                .get(&tokenizer_id)
                .expect("запись вставлена строкой выше")
        }
    };
    let encoding = tokenizer
        .encode(text.as_str(), false)
        .map_err(|e| format!("энкод «{}»: {}", tokenizer_id, e))?;
    Ok(encoding.get_ids().len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Минимальный byte-level BPE без merges — символьный энкод (детерминированный).
    const MINIMAL_BPE: &str = r#"{
        "version": "1.0",
        "model": {
            "type": "BPE",
            "vocab": {"п": 0, "р": 1, "и": 2, "в": 3, "е": 4, "т": 5, " ": 6, "м": 7, "у": 8},
            "merges": []
        }
    }"#;

    #[test]
    fn counts_per_character_on_minimal_bpe() {
        // Уникальный id на тест — кэш модульный, cargo test гоняет параллельно.
        let n = count_tokens("bpe-basic".into(), MINIMAL_BPE.into(), "привет".into())
            .expect("энкод");
        assert_eq!(n, 6, "без merges каждая буква = токен");
    }

    #[test]
    fn empty_text_is_zero_tokens() {
        let n = count_tokens("bpe-empty".into(), MINIMAL_BPE.into(), String::new())
            .expect("энкод");
        assert_eq!(n, 0);
    }

    #[test]
    fn broken_json_is_an_honest_error() {
        let err = count_tokens("broken-json".into(), "{битый".into(), "x".into())
            .expect_err("битый json обязан дать Err");
        assert!(err.contains("tokenizer.json"), "ошибка называет источник: {}", err);
    }

    #[test]
    fn cache_reuses_parsed_tokenizer() {
        let first =
            count_tokens("m1".into(), MINIMAL_BPE.into(), "привет".into()).expect("первый");
        let second =
            count_tokens("m1".into(), MINIMAL_BPE.into(), "миму".into()).expect("второй");
        assert_eq!(first, 6);
        assert_eq!(second, 4, "второй вызов из кэша (разные входы — разные счёты)");
    }
}
