//! Spill больших выводов инструментов и чтение страниц.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и содержимое тестов не менялись.

use super::*;

    #[test]
    fn spill_if_large_keeps_small_output_unchanged() {
        let small = "короткий результат инструмента";
        let (out, spilled) = spill_if_large(small, "agent1", 0);
        assert!(!spilled.is_some());
        assert_eq!(out, small);
    }

    #[test]
    fn spill_if_large_writes_file_and_condenses() {
        // ASCII: 9000 байт < лимит read_spill (16000 байт), но > SPILL_THRESHOLD (8000 символов).
        let big = "A".repeat(9000);
        let (out, spilled) = spill_if_large(&big, "agent1", 7);
        let path = spilled.expect("большой вывод должен быть сохранён в spill");
        assert!(path.exists(), "spill-файл должен существовать");
        // Модель видит выжимку, а не 9000 символов
        assert!(out.len() < big.len());
        assert!(out.contains("сохранён в файл spills"));
        // По умолчанию — полное содержимое (в пределах страницы 16000).
        let restored = read_spill_file(&path.to_string_lossy(), 1, 16000).expect("чтение spill");
        assert_eq!(restored, big);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_spill_pages_by_offset_and_limit() {
        let big = "abcdefghij".repeat(1000); // 10000 символов > SPILL_THRESHOLD
        let (_, spilled) = spill_if_large(&big, "agent1", 8);
        let path = spilled.expect("должен быть spill");
        // Страница по 200 символов с 401-го (1-based).
        let page = read_spill_file(&path.to_string_lossy(), 401, 200).expect("чтение страницы");
        // 401-й char (1-based) = idx 400 = "abcdefghij"[0..] → 'a'... проверим диапазон.
        assert!(page.starts_with("abcdefghij".repeat(20).as_str()), "страница с 401го: {}", &page[..40]);
        assert!(page.contains("Продолжай с offset=601"), "hint продолжения: {}", &page[page.len().saturating_sub(80)..]);
        // Продолжение.
        let next = read_spill_file(&path.to_string_lossy(), 601, 200).expect("чтение след. страницы");
        assert!(next.starts_with("abcdefghij".repeat(20).as_str()));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_spill_is_utf8_safe_at_page_boundary() {
        // Кириллица (2 байта/символ): срез на 16000 БАЙТ падал бы на середине
        // символа; читаем по символам — паники быть не должно.
        let big = "ю".repeat(10000); // 20000 байт
        let (_, spilled) = spill_if_large(&big, "agent1", 9);
        let path = spilled.expect("должен быть spill");
        let page = read_spill_file(&path.to_string_lossy(), 1, 7000).expect("чтение");
        // Тело страницы — ровно 7000 символов на char-границе; после него идёт
        // hint продолжения (начинается с '\n'), т.е. до '\n' всё — 'ю'.
        let (body, hint) = page.split_once('\n').expect("hint после тела страницы");
        assert_eq!(body.chars().count(), 7000, "тело страницы без разрыва UTF-8");
        assert!(body.chars().all(|c| c == 'ю'));
        assert!(hint.contains("Продолжай с offset=7001"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_spill_file_rejects_paths_outside_spill_dir() {
        // Попытка прочитать файл вне директории spills должна упасть
        let outside = crate::infra::paths::exe_dir().to_string_lossy().to_string();
        let res = read_spill_file(&outside, 1, 16000);
        assert!(res.is_err(), "чтение вне spill-директории запрещено");
    }
