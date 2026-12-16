//! Аудио-кандидаты (Этап 3: голос RefMod-карточек).
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026) без изменений.

use super::*;

    // ── Аудио-кандидаты (Этап 3: голос RefMod-карточек) ──

    fn audio_attachment(name: &str, data: &str) -> ChatAttachment {
        ChatAttachment {
            file_name: name.to_string(),
            mime_type: "audio/wav".to_string(),
            data_base64: data.to_string(),
            file_path: None,
            is_dir: Some(false),
        }
    }

    /// Аудио-вложения попадают в СВОЙ каталог (aud_req/aud_hist), не смешиваясь
    /// с картинками: счётчики и алиасы независимы.
    #[test]
    fn audio_candidates_get_own_aliases_and_prompt() {
        let messages = vec![message(
            "msg_1",
            "user",
            "вот голос",
            vec![
                audio_attachment("voice_req.wav", "cur"),
                attachment("current.png", "img"),
            ],
        )];
        // Текущий запрос — аудио-сэмпл (первый аргумент build), как из чата.
        let media = RequestMedia::build(&[audio_attachment("voice_req.wav", "cur")], &messages);
        let audio_ids = media
            .audio_candidates
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(audio_ids.len(), 1, "одно аудио-вложение: {}", audio_ids.len());
        let audio_prompt = media.audio_candidates_prompt();
        assert!(audio_prompt.contains("aud_req_0"), "{}", audio_prompt);
        assert!(audio_prompt.contains("voice_req.wav"), "{}", audio_prompt);
        assert!(
            audio_prompt.contains("source_audio_ids"),
            "футер про usage тулов: {}",
            audio_prompt
        );
        // Картинный каталог при этом аудио не содержит.
        let image_prompt = media.candidate_prompt();
        assert!(!image_prompt.contains("voice_req.wav"), "{}", image_prompt);
    }

    /// История: аудио из прошлых сообщений — aud_hist_NN (отдельный счётчик),
    /// skip-current работает и для аудио (текущий сэмпл не дублируется hist).
    #[test]
    fn audio_history_and_skip_current() {
        let messages = vec![
            message("msg_1", "user", "старый голос", vec![audio_attachment("old.wav", "old")]),
            message(
                "msg_2",
                "user",
                "новый голос",
                vec![audio_attachment("new.wav", "new")],
            ),
        ];
        // Текущий запрос — аудио из последнего юзер-сообщения.
        let media = RequestMedia::build(&[audio_attachment("new.wav", "new")], &messages);
        let prompt = media.audio_candidates_prompt();
        assert!(prompt.contains("aud_req_0") && prompt.contains("new.wav"), "{}", prompt);
        assert!(prompt.contains("aud_hist_") && prompt.contains("old.wav"), "{}", prompt);
        // Дедупликация: текущий сэмпл не живёт и как hist.
        let new_hist = prompt
            .lines()
            .filter(|line| line.contains("new.wav") && line.contains("aud_hist"))
            .count();
        assert_eq!(new_hist, 0, "текущий сэмпл не дублируется в истории: {}", prompt);
    }

    /// resolve_audio_arguments: ids ОПЦИОНАЛЬНЫ (нет → Ok(vec![])), валидные
    /// резолвятся, неизвестные — честная ошибка.
    #[test]
    fn resolve_audio_arguments_optional_and_strict() {
        let messages = vec![message(
            "msg_1",
            "user",
            "голос",
            vec![audio_attachment("voice.wav", "cur")],
        )];
        let media = RequestMedia::build(&[], &messages);
        let audio_id = media.audio_candidates[0].id.clone();
        // Нет поля → пусто (тул сам решает обязательность).
        assert!(
            media
                .resolve_audio_arguments(&serde_json::json!({}), &messages)
                .unwrap()
                .is_empty()
        );
        // Валидный id → резолв в аттачмент.
        let resolved = media
            .resolve_audio_arguments(
                &serde_json::json!({"source_audio_ids": [audio_id]}),
                &messages,
            )
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].file_name, "voice.wav");
        // Неизвестный id → ошибка.
        assert!(
            media
                .resolve_audio_arguments(
                    &serde_json::json!({"source_audio_ids": ["aud_nonexistent"]}),
                    &messages,
                )
                .is_err()
        );
    }
