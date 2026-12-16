//! Каталог медиа: сборка из истории/запроса, алиасы, резолв id, image-промпты.
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026) без изменений.

use super::*;

    #[test]
    fn catalog_keeps_all_history_images_and_deduplicates_current_request() {
        let current = attachment("current.png", "current");
        let messages = vec![
            message("msg_1", "image_generator", "first result", vec![attachment("one.png", "one")]),
            message("msg_2", "user", "edit this", vec![current.clone()]),
            message("msg_3", "image_generator", "second result", vec![attachment("two.png", "two")]),
        ];
        let media = RequestMedia::build(&[current], &messages);
        let prompt = media.candidate_prompt();
        let ids = prompt
            .lines()
            .filter_map(|line| line.split("id=\"").nth(1))
            .filter_map(|value| value.split('"').next())
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], "req_0");
        assert!(ids[1..].iter().all(|id| id.starts_with("hist_")));
    }

    #[test]
    fn resolve_preserves_model_selected_order() {
        let messages = vec![
            message("msg_1", "user", "sources", vec![attachment("one.png", "one")]),
            message("msg_2", "user", "sources", vec![attachment("two.png", "two")]),
        ];
        let media = RequestMedia::empty();
        let candidates = RequestMedia::build(&[], &messages);
        let two_id = candidates
            .candidates
            .iter()
            .find(|candidate| candidate.file_name == "two.png")
            .map(|candidate| candidate.id.clone())
            .unwrap();
        let one_id = candidates
            .candidates
            .iter()
            .find(|candidate| candidate.file_name == "one.png")
            .map(|candidate| candidate.id.clone())
            .unwrap();
        let resolved = candidates.resolve(&[two_id, one_id], &messages).unwrap();
        assert_eq!(resolved[0].file_name, "two.png");
        assert_eq!(resolved[1].file_name, "one.png");
        assert!(media.current_attachments().is_empty());
    }

    /// Политика видимости (28.10.2026): пути в контексте каталога ВИДНЫ.
    #[test]
    fn candidate_prompt_shows_filesystem_paths() {
        let messages = vec![message(
            "msg_1",
            "image_generator",
            "saved at D:\\private\\output\\image.png; /home/user/image.png; output/image.png; \\\\server\\share\\image.png",
            vec![attachment("image.png", "data")],
        )];
        let prompt = RequestMedia::build(&[], &messages).candidate_prompt();
        assert!(prompt.contains("D:\\private\\output\\image.png"), "{}", prompt);
        assert!(prompt.contains("/home/user/image.png"), "{}", prompt);
        assert!(
            !prompt.contains("Файловые пути не используй"),
            "запрет путей удалён из каталога"
        );
    }

    /// Не-image вложения попадают в attachment_refs (баг «видны только картинки»).
    #[test]
    fn attachment_refs_include_non_images_and_history() {
        let jhd = ChatAttachment {
            file_name: "карта.jhd".to_string(),
            mime_type: "application/octet-stream".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Users\\user\\Desktop\\карта.jhd".to_string()),
            is_dir: Some(false),
        };
        let current = message("msg_1", "user", "текущий ход", vec![jhd.clone()]);
        let old_jhd = ChatAttachment {
            file_name: "старая.jhd".to_string(),
            mime_type: "application/octet-stream".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Downloads\\старая.jhd".to_string()),
            is_dir: Some(false),
        };
        let old = message("msg_0", "user", "прошлый ход", vec![old_jhd.clone()]);

        let media = RequestMedia::build(std::slice::from_ref(&jhd), &[old, current]);

        let refs = media.attachment_refs().to_vec();
        assert_eq!(refs.len(), 2, "current + history: {:?}", refs);
        assert_eq!(refs[0].get("origin").and_then(|v| v.as_str()), Some("current"));
        assert_eq!(
            refs[0].get("file_path").and_then(|v| v.as_str()),
            Some("C:\\Users\\user\\Desktop\\карта.jhd")
        );
        assert_eq!(refs[1].get("origin").and_then(|v| v.as_str()), Some("history"));

        // allow-read: пути ОБЕИХ вложений (текущее + история) — юзер явно отдал
        // оба файла в чат; повторный вопрос без прикрепления берёт из истории.
        let paths = media.current_attachment_paths();
        assert_eq!(
            paths,
            vec![
                "C:\\Users\\user\\Desktop\\карта.jhd".to_string(),
                "C:\\Downloads\\старая.jhd".to_string(),
            ]
        );

        // Строки видимости — только текущего запроса (история уже видна
        // в `{{ messages }}` через content_with_attachments).
        let lines = media.current_attachment_lines();
        assert!(
            lines.contains("[Вложение: карта.jhd → C:\\Users\\user\\Desktop\\карта.jhd]"),
            "{}",
            lines
        );
        assert!(!lines.contains("старая.jhd"), "строки видимости — только current");
    }

    #[test]
    fn history_ids_survive_previous_message_deletion() {
        // Реальный id (hex) стабилен по содержанию сообщения; алиас — нет
        // (нумерация от старых к новым сдвигается при удалении соседа).
        // Сравнивая `id`, проверяем инвариант легаси-формы.
        let first = message("msg_1", "user", "one", vec![attachment("one.png", "one")]);
        let kept = message("msg_2", "user", "two", vec![attachment("two.png", "two")]);
        let before = RequestMedia::build(&[], &[first.clone(), kept.clone()]);
        let after = RequestMedia::build(&[], &[kept]);
        let before_id = before
            .candidates
            .iter()
            .find(|candidate| candidate.message_id == "msg_2")
            .map(|candidate| candidate.id.clone())
            .unwrap();
        let after_id = after
            .candidates
            .iter()
            .next()
            .map(|candidate| candidate.id.clone())
            .unwrap();
        assert_eq!(after_id, before_id);
    }

    /// F1 (29.10.26): алиасы короткие и уникальные, нумерация истории —
    /// от старых к новым. Никаких 16-символьных hex в форме для модели.
    #[test]
    fn catalog_aliases_are_short_sequential_and_unique() {
        let messages = vec![
            message("msg_1", "image_generator", "first", vec![attachment("one.png", "one")]),
            message("msg_2", "user", "second", vec![attachment("two.png", "two")]),
            message("msg_3", "image_generator", "third", vec![attachment("three.png", "three")]),
        ];
        let media = RequestMedia::build(&[], &messages);
        let aliases = media.candidate_ids();
        assert_eq!(aliases, vec!["hist_01", "hist_02", "hist_03"], "{:?}", aliases);
        // Уникальность (инвариант на любом размере каталога).
        let unique: std::collections::HashSet<_> = aliases.iter().collect();
        assert_eq!(unique.len(), aliases.len());
        // Короткость: каждый алиас короче любого hex-идентификатора
        // (> 16+5 символов в легаси-форме) — вся суть F1.
        for alias in &aliases {
            assert!(alias.len() <= 10, "алиас {} слишком длинный", alias);
        }
    }

    /// F1: промпт модели показывает ТОЛЬКО алиасы — сырой hex покидает хост.
    #[test]
    fn candidate_prompt_shows_aliases_not_hex() {
        let messages = vec![message(
            "msg_1",
            "image_generator",
            "result",
            vec![attachment("image.png", "data")],
        )];
        let media = RequestMedia::build(&[], &messages);
        let prompt = media.candidate_prompt();
        let real_id = media
            .candidates
            .iter()
            .next()
            .map(|candidate| candidate.id.clone())
            .unwrap();
        assert!(real_id.starts_with("hist_") && real_id.len() > 10, "{}", real_id);
        assert!(!prompt.contains(&real_id), "hex утёк в промпт: {}", prompt);
        assert!(prompt.contains("id=\"hist_01\""), "{}", prompt);
        // Список допустимых в ошибках — тоже алиасы.
        let error = media.resolve(&["нет-такого-id".to_string()], &messages).unwrap_err();
        assert!(error.contains("hist_01"), "{}", error);
        assert!(!error.contains(&real_id), "hex утёк в ошибку: {}", error);
    }

    /// F1: алиас принимает канонизацию/кавычки/обрамление и полный
    /// fuzzy-класс (≤2 правок) — как раньше делал hex; легаси hex тоже
    /// принимается.
    #[test]
    fn resolve_accepts_alias_forms_and_legacy_hex() {
        let messages = vec![
            message("msg_1", "user", "sources", vec![attachment("one.png", "one")]),
            message("msg_2", "user", "sources", vec![attachment("two.png", "two")]),
        ];
        let media = RequestMedia::build(&[], &messages);
        // Точный алиас + обрамление кавычками/скобками/лишним подчёркиванием.
        for form in ["hist_01", "\"hist_01\"", "(hist_01)", "hist__01"] {
            let resolved = media
                .resolve(&[form.to_string()], &messages)
                .unwrap_or_else(|error| panic!("форма '{}' должна резолвиться: {}", form, error));
            assert_eq!(resolved[0].file_name, "one.png");
        }
        // Легаси: точный hex-id из прошлых прогонов продолжает работать.
        let real_id = media
            .candidates
            .iter()
            .next()
            .map(|candidate| candidate.id.clone())
            .unwrap();
        let resolved = media.resolve(&[real_id], &messages).unwrap();
        assert_eq!(resolved[0].file_name, "one.png");
    }

    #[test]
    fn catalog_has_no_history_limit() {
        let messages = (0..25)
            .map(|index| {
                message(
                    &format!("msg_{index}"),
                    "image_generator",
                    "result",
                    vec![attachment(&format!("{index}.png"), &format!("data-{index}"))],
                )
            })
            .collect::<Vec<_>>();
        let media = RequestMedia::build(&[], &messages);
        assert_eq!(media.candidate_ids().len(), 25);
    }

    #[test]
    fn candidate_prompt_explains_reference_roles() {
        let messages = vec![message(
            "msg_1",
            "user",
            "source",
            vec![attachment("one.png", "one"), attachment("two.png", "two")],
        )];
        let prompt = RequestMedia::build(&[], &messages).candidate_prompt();
        assert!(prompt.contains("<image1>"), "роль холста: {}", prompt);
        assert!(prompt.contains("<image2>"), "роль источника: {}", prompt);
    }

    #[test]
    fn unknown_id_returns_valid_candidates() {
        let messages = vec![message("msg_1", "user", "source", vec![attachment("one.png", "one")])];
        let media = RequestMedia::build(&[], &messages);
        let valid_id = media.candidate_ids().into_iter().next().unwrap().to_string();
        let error = media.resolve(&["C:\\image.png".to_string()], &messages).unwrap_err();
        assert!(error.contains(&valid_id));
        assert!(error.contains("Неизвестный source_image_id"));
    }
