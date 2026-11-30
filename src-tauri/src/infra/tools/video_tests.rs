use super::*;

fn test_ctx(registry: Option<&ImageArtifactRegistry>) -> ToolCtx<'_> {
    test_ctx_for("test", registry)
}

/// Отдельный session_id для герметичных тестов памяти последнего видео
/// (статический LAST_VIDEO_REQUESTS общий на процесс — изоляция по ключу).
fn test_ctx_for<'a>(
    session_id: &'a str,
    registry: Option<&'a ImageArtifactRegistry>,
) -> ToolCtx<'a> {
    ToolCtx {
        workspace_root: std::path::Path::new("."),
        write_root: std::path::Path::new("."),
        write_outside: crate::infra::tools::WriteOutside::Prompt,
        session_id,
        approver: crate::infra::permissions::test_approver(),
        agent_id: "test_agent",
        bins_dir: std::path::Path::new("."),
        image_artifacts: registry,
    }
}

#[test]
fn video_schema_only_for_declared_tool() {
    // video-тулы объявляют MediaGen; билдер fail-closed без реестра → all-available.
    crate::infra::capabilities::test_all_available_registry();
    let schemas = video_tool_schemas(&["generate_video".to_string()]);
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0].0, "media");
    assert_eq!(schemas[0].1, "generate_video");
    // Рефайн — ОТДЕЛЬНЫЙ тул (2.6 Euler-PRP): объявляется вместе с
    // generate_video, схема пустая — передавать нечего (структурная защита).
    let with_refine = video_tool_schemas(&[
        "generate_video".to_string(),
        "refine_last_video".to_string(),
    ]);
    assert_eq!(with_refine.len(), 2, "оба тула объявляются");
    assert_eq!(with_refine[1].1, "refine_last_video");
    let refine_props = with_refine[1]
        .2
        .pointer("/inputSchema/properties")
        .and_then(|v| v.as_object());
    assert!(refine_props.is_some_and(|p| p.is_empty()), "схема рефайн-тула пуста");
    let only_refine = video_tool_schemas(&["refine_last_video".to_string()]);
    assert_eq!(only_refine.len(), 1, "рефайн-тул объявляется и без генерации");
    // prompt_en не required: гейт пустого промпта — runtime-отказ тула.
    let required = schemas[0]
        .2
        .pointer("/inputSchema/required")
        .and_then(|value| value.as_array());
    assert!(
        required.is_none()
            || !required
                .unwrap()
                .iter()
                .any(|v| v == "prompt_en"),
        "prompt_en не required: рефайн вызывается без промпта"
    );
    // generate_image-агент НЕ получает видео-тул.
    assert!(video_tool_schemas(&[]).is_empty());
    assert!(video_tool_schemas(&["generate_image".to_string()]).is_empty());
}

#[test]
fn video_schema_documents_motion_and_quality() {
    let tool = GenerateVideo;
    assert!(tool.description().contains("видео"), "{}", tool.description());
    let params = tool.parameters();
    let seconds = params.pointer("/properties/seconds").unwrap();
    assert_eq!(
        seconds.get("maximum").and_then(|v| v.as_i64()),
        Some(15),
        "лимит агента в схеме = 15 сек, финальный кламп — в плагине по max_seconds каталога"
    );
    assert_eq!(
        seconds.get("minimum").and_then(|v| v.as_i64()),
        Some(1)
    );
    let mq = params.pointer("/properties/max_quality").unwrap();
    assert_eq!(mq.get("type").and_then(|v| v.as_str()), Some("boolean"));
    let ks = params.pointer("/properties/keep_last_seed").unwrap();
    assert_eq!(ks.get("type").and_then(|v| v.as_str()), Some("boolean"));
}

#[test]
fn video_result_uses_opaque_artifact_id() {
    let registry = ImageArtifactRegistry::new();
    let ctx = test_ctx(Some(&registry));
    let output = format_video_result(
        VideoRunOutput {
            path: "D:\\private\\clip.webm".to_string(),
            time_sec: 12.5,
            seed: 123456789,
            refined: false,
        },
        &ctx,
    )
    .unwrap();
    assert!(output.contains("[VIDEO_SAVED id=artifact_1]"), "{}", output);
    assert!(output.contains("seed=123456789"), "{}", output);
    assert!(
        !output.contains("улучшено"),
        "драфт не помечается рефайном: {}",
        output
    );
    assert!(!output.contains("D:\\private"), "путь не должен светиться в промпте");
    // Рефайн-приписка: маркер остаётся парсируемым (id первым в скобках).
    let refined = format_video_result(
        VideoRunOutput {
            path: "D:\\private\\clip.webm".to_string(),
            time_sec: 400.0,
            seed: 42,
            refined: true,
        },
        &ctx,
    )
    .unwrap();
    assert!(refined.contains("seed=42"), "{}", refined);
    assert!(refined.contains("улучшено"), "{}", refined);
    assert_eq!(
        extract_saved_video_id(&refined),
        Some("artifact_2".to_string()),
        "маркер рефайна парсится attach-механикой"
    );
}

#[test]
fn unknown_tool_returns_none_and_empty_prompt_is_usage() {
    let ctx = test_ctx(None);
    assert!(execute_video_tool("nope", &serde_json::json!({}), &ctx, &[]).is_none());
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "   "}),
        &ctx,
        &[],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    assert!(matches!(err, ToolError::Usage(_)));
}

/// Схема тула объявляет вход картинок: source_image_ids (1–3 ID: first_frame —
/// ровно один, reference — до трёх референсов) — опционален, t2va остаётся
/// путём по умолчанию (образец media_tests.rs).
#[test]
fn video_schema_declares_source_image_ids() {
    let tool = GenerateVideo;
    let params = tool.parameters();
    let ids = params
        .pointer("/properties/source_image_ids")
        .expect("source_image_ids объявлен в схеме");
    assert_eq!(ids.get("type").and_then(|v| v.as_str()), Some("array"));
    assert_eq!(ids.get("minItems").and_then(|v| v.as_i64()), Some(1));
    // Лимит 3 — структурный: референсов >6 модель ломает следование (§9 BUNDLES),
    // тул принимает 1–3; schema-гейт + счётный отказ тула.
    assert_eq!(ids.get("maxItems").and_then(|v| v.as_i64()), Some(3));
    let ids_desc = ids.get("description").and_then(|v| v.as_str()).unwrap_or("");
    assert!(ids_desc.contains("reference"), "схема описывает ref-ветку: {}", ids_desc);
    // Не в required: видео с нуля по тексту — легальный вызов без картинок.
    // Массив required в схеме отсутствует; если вернётся, source_image_ids
    // в нём быть не должно.
    let required = params.pointer("/required").and_then(|v| v.as_array());
    assert!(!required.is_some_and(|r| r.iter().any(|v| v == "source_image_ids")));
    assert!(tool.description().contains("source_image_ids"));
}

/// LoRA-стек в схеме тула: поля lora/lora_strength задекларированы,
/// prompt_en документирует прокидку реплики речи (русская речь — дословно).
#[test]
fn video_schema_declares_lora_stack_and_speech() {
    let tool = GenerateVideo;
    let params = tool.parameters();
    let lora = params
        .pointer("/properties/lora")
        .expect("lora объявлен в схеме");
    assert_eq!(lora.get("type").and_then(|v| v.as_str()), Some("array"));
    // Шаг 6 (баг 01.11.26): minItems удалён — `lora: []` легален («без лор»).
    assert_eq!(lora.get("minItems").and_then(|v| v.as_i64()), None);
    let strength = params
        .pointer("/properties/lora_strength")
        .expect("lora_strength объявлен в схеме");
    assert_eq!(strength.get("maximum").and_then(|v| v.as_f64()), Some(2.0));
    let prompt_en = params
        .pointer("/properties/prompt_en")
        .and_then(|v| v.get("description"))
        .and_then(|v| v.as_str())
        .expect("описание prompt_en");
    assert!(
        prompt_en.contains("says in Russian"),
        "схема несёт формат речи с маркером языка: {}",
        prompt_en
    );
    assert!(prompt_en.contains("No subtitles"), "схема несёт запрет субтитров");
}

/// lora_strength без lora — НЕ ошибка: параметр игнорируется, тул идёт без лор
/// (Шаг 6, баг 01.11.26; герметично — контракт extract_lora_request на границе,
/// общей с media). Прежний Usage с текстом «передайте массив имён lora»
/// вынуждал модель выдумывать несуществующие имена.
#[test]
fn video_lora_strength_without_lora_is_ignored() {
    let extracted = crate::infra::tools::media::media_lora::extract_lora_request(
        &serde_json::json!({"prompt_en": "тест", "lora_strength": 1.5}),
    )
    .expect("сила без lora — легальный вызов");
    assert!(extracted.is_none(), "лор нет — генерация продолжается без лор");
}

/// Пустой массив lora ≡ отсутствие поля — легальное «без лор» (Шаг 6; герметично
/// на границе extract_lora_request: тул дальше идёт штатным путём без лор).
#[test]
fn video_empty_lora_array_means_no_lora() {
    let extracted = crate::infra::tools::media::media_lora::extract_lora_request(
        &serde_json::json!({"prompt_en": "тест", "lora": []}),
    )
    .expect("пустой массив — легальный вызов");
    assert!(extracted.is_none(), "lora: [] = генерация без лор");
}

/// Счётные отказы ролей — Usage ДО всякого resolve (без обращения к диску):
/// first_frame = ровно один, reference = ≤3, вложения без роли = честный отказ.
#[test]
fn video_refuses_wrong_attachment_counts_before_resolve() {
    let ctx = test_ctx(None);
    let mk = |name: &str| crate::infra::ChatAttachment {
        file_name: format!("{}.png", name),
        mime_type: "image/png".to_string(),
        data_base64: String::new(),
        file_path: Some(format!("D:\\no\\{}.png", name)),
        is_dir: Some(false),
    };
    // first_frame с двумя картинками — РОВНО одну.
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест", "image_usage": "first_frame"}),
        &ctx,
        &[mk("a"), mk("b")],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("РОВНО одну"), "отказ называет лимит: {}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
    // reference с четырьмя картинками — структурный лимит 3.
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест", "image_usage": "reference"}),
        &ctx,
        &[mk("a"), mk("b"), mk("c"), mk("d")],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("от 1 до 3"), "отказ называет лимит референсов: {}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
    // Две картинки без роли — отказ с выбором роли (молча взять первую = потеря).
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест"}),
        &ctx,
        &[mk("a"), mk("b")],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("без роли"), "отказ требует роль: {}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
}

/// Гейт режима бандла: запрос режима, которого нет в modes, — честный
/// Usage-отказ с инструкцией, а НЕ тихая деградация. Синтетические мутации
/// встроенного каталога (герметично, без реального конфига машины).
#[test]
fn video_refuses_unsupported_mode_on_bundle() {
    // uni-бандл умеет i2va и ref2va — гейт пропускает оба.
    let uni = plugin_media_gen_engine::engine::video_bundle_by_name("minimax_h3_uni-q3k")
        .expect("uni-бандл в каталоге");
    assert!(uni.modes.iter().any(|m| m == "i2va"));
    assert!(uni.modes.iter().any(|m| m == "ref2va"));
    assert!(ensure_bundle_supports_mode(&uni, "i2va").is_ok());
    assert!(ensure_bundle_supports_mode(&uni, "ref2va").is_ok());
    assert!(ensure_bundle_supports_mode(&uni, "t2va").is_ok());
    // ref2va-запрос на бандле без ref2va — отказ называет режим.
    let mut frames_only = uni.clone();
    frames_only.modes = vec!["t2va".to_string(), "i2va".to_string(), "fl2va".to_string()];
    let err = ensure_bundle_supports_mode(&frames_only, "ref2va").unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("не поддерживает режим «ref2va»"), "{}", msg);
            assert!(msg.contains("modes"), "отказ перечисляет modes: {}", msg);
            assert!(msg.contains("Настройки"), "отказ даёт инструкцию: {}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
    // Бандл вообще без modes (добавленный кодом) — гейт отказывает.
    let mut no_modes = uni;
    no_modes.modes.clear();
    assert!(ensure_bundle_supports_mode(&no_modes, "t2va").is_err());
}

/// Гейт роли картинки (§00.2): раньше состояния «роль» не существовало и
/// диспетчер при любом вложении принуждал i2va (эскиз-референс становился
/// первым кадром; сессия 1793324737511 — 2 попытки впустую). Теперь выбор явный;
/// reference = реальные референсы движка (1–3 ID).
#[test]
fn video_image_gate_matrix() {
    // Без вложений и без роли — t2va разрешён.
    assert!(video_image_gate_error(None, false, false).is_none());
    // Вложения есть + source_image_ids без роли — легаси-путь i2va разрешён.
    assert!(video_image_gate_error(None, true, true).is_none());
    // reference с ID — референсы движка, разрешено (счёт проверяет тул).
    assert!(video_image_gate_error(Some("reference"), true, true).is_none());
    // reference без ID при вложениях — отказ: картинки тихо не дойдут до движка.
    assert!(video_image_gate_error(Some("reference"), false, true).is_some());
    // reference без ID и без вложений — бессмысленная роль, но не потеря
    // данных: t2va продолжается.
    assert!(video_image_gate_error(Some("reference"), false, false).is_none());
    // first_frame без источника — отказ; с источником — ок (в т.ч. из истории).
    assert!(video_image_gate_error(Some("first_frame"), false, false).is_some());
    assert!(video_image_gate_error(Some("first_frame"), true, false).is_none());
    // Вложения есть, роль не выбрана, ID нет — принудительный выбор с обоими режимами.
    let err = video_image_gate_error(None, false, true).expect("выбор роли обязателен");
    assert!(err.contains("first_frame") && err.contains("reference"), "{}", err);
    // Неизвестное значение — отказ с перечнем допустимых.
    let err = video_image_gate_error(Some("canvas"), false, false).expect("неизвестная роль");
    assert!(err.contains("first_frame") && err.contains("reference"), "{}", err);
}

/// Схема тула объявляет image_usage (обе роли) и не делает его required:
/// t2va без вложений остаётся легальным вызовом.
#[test]
fn video_schema_declares_image_usage() {
    let tool = GenerateVideo;
    let params = tool.parameters();
    let usage = params
        .pointer("/properties/image_usage")
        .expect("image_usage объявлен в схеме");
    assert_eq!(usage.get("type").and_then(|v| v.as_str()), Some("string"));
    let variants = usage
        .get("enum")
        .and_then(|v| v.as_array())
        .expect("enum ролей");
    assert_eq!(variants.len(), 2);
    assert!(variants.iter().any(|v| v == "first_frame"));
    assert!(variants.iter().any(|v| v == "reference"));
    let required = params.pointer("/required").and_then(|v| v.as_array());
    assert!(!required.is_some_and(|r| r.iter().any(|v| v == "image_usage")));
    assert!(tool.description().contains("image_usage"));
    assert!(tool.description().contains("ПЕРВЫМ КАДРОМ"));
    // reference задокументирован как референсы движка (1–3 ID).
    let usage_desc = usage.get("description").and_then(|v| v.as_str()).unwrap_or("");
    assert!(usage_desc.contains("1–3"), "reference описывает 1–3 референса: {}", usage_desc);
}

#[test]
fn video_artifact_resolves_only_for_generate_video() {
    let registry = ImageArtifactRegistry::new();
    let id = registry
        .register("D:\\private\\a.webm".to_string(), "generate_video")
        .unwrap();
    assert!(registry.resolve(&id, "generate_video").is_ok());
    // Кросс-инструментальный доступ запрещён (тот же реестр, что у image-тулов).
    assert!(registry.resolve(&id, "generate_image").is_err());
    assert!(registry.resolve("artifact_999", "generate_video").is_err());
}

#[test]
fn extract_saved_video_id_parses_marker() {
    assert_eq!(
        extract_saved_video_id("[VIDEO_SAVED id=artifact_7] Готово за 1.0 сек"),
        Some("artifact_7".to_string())
    );
    assert_eq!(extract_saved_video_id("нет маркера"), None);
}

// ── Голос RefMod-карточки → ref_audios (Этап 3) ──

#[test]
fn refmod_voice_paths_carries_card_voice() {
    use std::path::PathBuf;
    use plugin_media_gen_engine::engine::RefModBundle;
    let make = |voice: Option<PathBuf>| RefModBundle {
        slug: "char".to_string(),
        name: "Персонаж".to_string(),
        description: String::new(),
        frames: vec![PathBuf::from("C:/x/frames/frame_1.png")],
        voice,
        voice_desc: Some("низкий бас".to_string()),
    };
    // Голос есть → ровно один путь, абсолютный.
    let voiced = refmod_voice_paths(Some(&make(Some(PathBuf::from("C:/x/voice.wav")))));
    assert_eq!(voiced.len(), 1, "ровно один ref_audio (мульти-голос запрещён)");
    assert!(voiced[0].ends_with("voice.wav"), "{}", voiced[0]);
    // Карточка без голоса → пусто (t2va/ref2va без клонирования).
    assert!(refmod_voice_paths(Some(&make(None))).is_empty());
    // Карточки нет (вложения/чистый текст) → пусто.
    assert!(refmod_voice_paths(None).is_empty());
}

#[test]
fn video_schema_documents_card_voice() {
    let tool = GenerateVideo;
    let params = tool.parameters();
    let refmod = params
        .pointer("/properties/refmod/description")
        .and_then(|v| v.as_str())
        .expect("refmod объявлен в схеме");
    assert!(
        refmod.contains("ref_audios"),
        "схема описывает голос карточки: {}",
        refmod
    );
    assert!(
        refmod.contains("🎤"),
        "схема ссылается на 🎤-маркер каталога: {}",
        refmod
    );
    // Параметра source_audio_ids у generate_video нет и быть не должно:
    // голос приходит ТОЛЬКО из карточки (гейт источников).
    assert!(
        params.pointer("/properties/source_audio_ids").is_none(),
        "голос не через вложения"
    );
}


#[test]
fn attach_videos_uses_current_subcalls_and_file_path_no_base64() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("king_orch_video_{}_{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("vid.webm");
    std::fs::write(&clip, [0x1Au8, 0x45u8, 0xDFu8, 0xA3u8]).unwrap(); // EBML-заголовок
    let path_str = clip.to_string_lossy().to_string();

    let registry = ImageArtifactRegistry::new();
    let id = registry.register(path_str.clone(), "generate_video").unwrap();
    let sub_call = crate::infra::SubCall {
        agent_name: "video_maker".to_string(),
        prompt: String::new(),
        response: String::new(),
        time_sec: 0.0,
        tool_calls: vec![crate::infra::ToolCallInfo {
            tool_name: "generate_video".to_string(),
            arguments: "{}".to_string(),
            result: format!("[VIDEO_SAVED id={id}] Готово за 9.9 сек"),
        }],
        thinking: None,
    };
    let mut message = crate::infra::ChatMessage {
        id: Some("msg_1".to_string()),
        msg_type: "message".to_string(),
        content: String::new(),
        sub_calls: Some(vec![sub_call]),
        author: Some("video_maker".to_string()),
        model: None,
        time_sec: None,
        attachments: None,
        phase: Some(2),
        author_name: None,
    };
    let current_sub_calls = message.sub_calls.clone().unwrap_or_default();
    let attached = attach_saved_videos_from_sub_calls(&mut message, &current_sub_calls, &registry)
        .unwrap();
    assert_eq!(attached, 1);
    let att = &message.attachments.as_ref().unwrap()[0];
    assert_eq!(att.file_name, "vid.webm");
    assert_eq!(att.mime_type, "video/webm");
    // Главный инвариант: клип идёт ПО ПУТИ, base64 пуст (webm — десятки МБ).
    assert_eq!(att.data_base64, "");
    assert_eq!(att.file_path.as_deref(), Some(path_str.as_str()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn attach_videos_skips_other_tools_and_unknown_ids_survive() {
    let registry = ImageArtifactRegistry::new();
    let image_id = registry
        .register("D:\\no\\img.png".to_string(), "generate_image")
        .unwrap();
    // Маркер image-tула в sub_call generate_video НЕ резолвится (кросс-тул) —
    // остальный артефакт отсутствует, attach вернуть 0 без паники.
    let sub_call = crate::infra::SubCall {
        agent_name: "video_maker".to_string(),
        prompt: String::new(),
        response: String::new(),
        time_sec: 0.0,
        tool_calls: vec![crate::infra::ToolCallInfo {
            tool_name: "generate_video".to_string(),
            arguments: "{}".to_string(),
            result: format!("[IMAGE_SAVED id={image_id}]"),
        }],
        thinking: None,
    };
    let mut message = crate::infra::ChatMessage {
        id: Some("msg_1".to_string()),
        msg_type: "message".to_string(),
        content: String::new(),
        sub_calls: Some(vec![sub_call]),
        author: Some("video_maker".to_string()),
        model: None,
        time_sec: None,
        attachments: None,
        phase: Some(2),
        author_name: None,
    };
    let current_sub_calls = message.sub_calls.clone().unwrap_or_default();
    // IMAGE_SAVED-маркер не парсится extract_saved_video_id → 0 без реестра-инъекции.
    let attached = attach_saved_videos_from_sub_calls(&mut message, &current_sub_calls, &registry);
    assert_eq!(attached.unwrap(), 0);
    assert!(message.attachments.is_none());
}

// ── RefMod-гейты (tasks/261104_0230-db2cb59c, Этап 1) ──

fn png_attachment(name: &str) -> crate::infra::ChatAttachment {
    crate::infra::ChatAttachment {
        file_name: format!("{}.png", name),
        mime_type: "image/png".to_string(),
        data_base64: String::new(),
        file_path: Some(format!("D:\\no\\{}.png", name)),
        is_dir: Some(false),
    }
}

/// Схема тула объявляет refmod: опциональная строка (карточка вместо вложений),
/// несовместимость с source_image_ids/image_usage задокументирована.
#[test]
fn video_schema_declares_refmod() {
    let tool = GenerateVideo;
    let params = tool.parameters();
    let refmod = params
        .pointer("/properties/refmod")
        .expect("refmod объявлен в схеме");
    assert_eq!(refmod.get("type").and_then(|v| v.as_str()), Some("string"));
    let required = params.pointer("/required").and_then(|v| v.as_array());
    assert!(
        !required.is_some_and(|r| r.iter().any(|v| v == "refmod")),
        "refmod опционален"
    );
    let desc = refmod.get("description").and_then(|v| v.as_str()).unwrap_or("");
    assert!(desc.contains("RefMod-карточки"), "{}", desc);
    assert!(desc.contains("НЕ сочетается"), "несовместимость с вложениями описана: {}", desc);
    assert!(
        desc.to_lowercase().contains("все кадры"),
        "все кадры карточки — референсы: {}",
        desc
    );
    assert!(tool.description().contains("RefMod"), "описание тула упоминает карточки");
}

/// Гейт источников (§00.2): refmod + вложения или image_usage — Usage ДО
/// обращения к диску: референсы либо из карточки, либо из вложений.
#[test]
fn video_refuses_refmod_with_attachments_or_role() {
    let ctx = test_ctx(None);
    // refmod + вложение.
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест", "refmod": "alice"}),
        &ctx,
        &[png_attachment("a")],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("либо из RefMod-карточки"), "{}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
    // refmod + роль reference (без вложений) — та же несовместимость.
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест", "refmod": "alice", "image_usage": "reference"}),
        &ctx,
        &[],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    assert!(matches!(err, ToolError::Usage(_)), "{:?}", err);
    // refmod + роль first_frame — Ref2VA нельзя с init-image (api.md).
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест", "refmod": "alice", "image_usage": "first_frame"}),
        &ctx,
        &[],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    assert!(matches!(err, ToolError::Usage(_)), "{:?}", err);
}

/// Неизвестный slug карточки — NotFound (честный отказ до движка).
#[test]
fn video_refmod_unknown_slug_is_not_found() {
    let ctx = test_ctx(None);
    let err = execute_video_tool(
        "generate_video",
        &serde_json::json!({"prompt_en": "тест", "refmod": "no_such_char_xyz"}),
        &ctx,
        &[],
    )
    .expect("generate_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::NotFound(msg) => {
            assert!(msg.contains("no_such_char_xyz"), "{}", msg);
        }
        other => panic!("ожидался NotFound, получен: {:?}", other),
    }
}

// ── Рефайн последнего видео (05.11.26; раздельный тул — 2.6 Euler-PRP 07.11.26) ──

/// Рефайн — ОТДЕЛЬНЫЙ тул (2.6 Euler-PRP, структурная защита): generate_video
/// больше НЕ содержит ни refine, ни final_quality (2.5 — качественный путь
/// = max_quality-цепочка), у refine_last_video — пустая схема (передать
/// нечего), оба идут мета-группой "media".
#[test]
fn refine_last_video_is_separate_tool_with_empty_schema() {
    let tool = GenerateVideo;
    let params = tool.parameters();
    assert!(
        params.pointer("/properties/refine").is_none(),
        "refine удалён из generate_video: улучшение — отдельный тул"
    );
    assert!(
        params.pointer("/properties/final_quality").is_none(),
        "final_quality удалён из generate_video (2.5)"
    );
    assert!(params.pointer("/properties/max_quality").is_some(), "max_quality объявлен");
    assert!(params.pointer("/properties/keep_last_seed").is_some(), "keep_last_seed объявлен");
    let refine_tool = RefineLastVideo;
    let schema = refine_tool.parameters();
    let props = schema.pointer("/properties").and_then(|v| v.as_object()).unwrap();
    assert!(props.is_empty(), "схема refine_last_video пуста: {:?}", props);
    assert_eq!(refine_tool.name(), "refine_last_video");
    let desc = refine_tool.description();
    assert!(desc.contains("ПОСЛЕДНЕЕ"), "{}", desc);
    assert!(desc.contains("НИКАКИХ аргументов"), "{}", desc);
    assert!(
        tool.description().contains("refine_last_video"),
        "generate_video направляет к новому тулу"
    );
}

/// Ветка refine:true диспетчера генерации заменена отдельным тулом (2.6):
/// чужие аргументы в refine_last_video — Usage (схема пустая, но молча
/// игнорировать лишнее нельзя).
#[test]
fn refine_last_video_refuses_any_arguments() {
    let ctx = test_ctx(None);
    let err = execute_video_tool(
        "refine_last_video",
        &serde_json::json!({"prompt_en": "a cat runs"}),
        &ctx,
        &[],
    )
    .expect("refine_last_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("не принимает аргументов"), "{}", msg);
            assert!(msg.contains("prompt_en"), "{}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
    let err = execute_video_tool(
        "refine_last_video",
        &serde_json::json!({"seconds": 8, "lora": [{"name": "x"}]}),
        &ctx,
        &[],
    )
    .expect("refine_last_video обрабатывается")
    .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("seconds"), "{}", msg);
            assert!(msg.contains("lora"), "{}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
}

/// Гейт памяти: рефайн без последнего видео в сессии — честный Usage
/// (молча генерировать новое видео нельзя). Уникальная сессия = пустая память.
#[test]
fn video_refine_without_history_refused() {
    let ctx = test_ctx_for("refine_no_history_session", None);
    // Гигиена: файл памяти от прошлых прогонов тестов не должен «оживлять» сессию
    // (память персистентна на диске).
    let _ = std::fs::remove_dir_all(video_session_outputs_dir("refine_no_history_session"));
    let err = execute_video_tool("refine_last_video", &serde_json::json!({}), &ctx, &[])
        .expect("refine_last_video обрабатывается")
        .unwrap_err();
    match err {
        ToolError::Usage(msg) => {
            assert!(msg.contains("Недавнего видео"), "{}", msg);
            assert!(msg.contains("сначала сгенерируй"), "{}", msg);
        }
        other => panic!("ожидался Usage, получен: {:?}", other),
    }
}

/// Память последнего запроса: store → lookup → перезапись (новый драфт
/// затирает старый), изоляция по сессиям.
#[test]
fn video_last_request_memory_roundtrip() {
    let session_a = "mem_roundtrip_a";
    let session_b = "mem_roundtrip_b";
    // Гигиена: память персистентна на диске — файлы прошлых прогонов тестов
    // затираем, иначе «пустая память» в начале окажется ложью.
    let _ = std::fs::remove_dir_all(video_session_outputs_dir(session_a));
    let _ = std::fs::remove_dir_all(video_session_outputs_dir(session_b));
    assert!(last_video_request(session_a).is_none(), "пустая память");
    remember_last_video(
        session_a,
        LastVideoReq {
            prompt: "first draft".to_string(),
            seconds: 5,
            refmod_slug: None,
            ref_paths: vec!["C:/ref/a.png".to_string()],
            ref_image_size_max: false,
            ref_audio_paths: Vec::new(),
            init_path: None,
            loras: Vec::new(),
            seed: 111,
            draft_plan: None,
            refined: false,
        },
    );
    remember_last_video(
        session_b,
        LastVideoReq {
            prompt: "other session".to_string(),
            seconds: 4,
            refmod_slug: Some("char".to_string()),
            ref_paths: Vec::new(),
            ref_image_size_max: true,
            ref_audio_paths: vec!["C:/v/voice.wav".to_string()],
            init_path: None,
            loras: Vec::new(),
            seed: 222,
            draft_plan: None,
            refined: false,
        },
    );
    let a = last_video_request(session_a).expect("запись A найдена");
    assert_eq!(a.prompt, "first draft");
    assert_eq!(a.seed, 111);
    assert!(!a.refined);
    // Изоляция сессий: у B свои поля.
    let b = last_video_request(session_b).expect("запись B найдена");
    assert_eq!(b.seed, 222);
    assert_eq!(b.refmod_slug.as_deref(), Some("char"));
    // Перезапись: новый прогон той же сессии затирает старый.
    remember_last_video(
        session_a,
        LastVideoReq {
            prompt: "second draft".to_string(),
            seconds: 5,
            refmod_slug: None,
            ref_paths: Vec::new(),
            ref_image_size_max: false,
            ref_audio_paths: Vec::new(),
            init_path: None,
            loras: Vec::new(),
            seed: 333,
            draft_plan: None,
            refined: true,
        },
    );
    let a2 = last_video_request(session_a).expect("перезаписано");
    assert_eq!(a2.prompt, "second draft");
    assert_eq!(a2.seed, 333);
    assert!(a2.refined, "флаг refined сохраняется");
    let _ = std::fs::remove_dir_all(video_session_outputs_dir(session_a));
    let _ = std::fs::remove_dir_all(video_session_outputs_dir(session_b));
}

/// Память рефайна переживает «рестарт» приложения: remember пишет файл рядом
/// с клипами сессии; после очистки оперативного кэша запись дочитывается с
/// диска (баг 06.11.26: рестарт стирал память → отказ → агент «выкрутился»
/// новой генерацией без карточки — чужой персонаж и чужой голос).
#[test]
fn video_refine_memory_survives_restart() {
    let session = format!(
        "zz_mem_persist_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("часы живы")
            .as_nanos()
    );
    let dir = video_session_outputs_dir(&session);
    let _ = std::fs::remove_dir_all(&dir);
    lock_last_video().take(); // «чистый лист» и в оперативке
    remember_last_video(
        &session,
        LastVideoReq {
            prompt: "vlad vlog".to_string(),
            seconds: 5,
            refmod_slug: Some("vlad_main".to_string()),
            ref_paths: vec!["C:/card/face.png".to_string()],
            ref_image_size_max: true,
            ref_audio_paths: vec!["C:/card/voice.wav".to_string()],
            init_path: None,
            loras: Vec::new(),
            seed: 424242,
            // План драфта точкой каталога X8b — проверяем сериализацию на диск.
            draft_plan: Some(VideoSamplingPlan {
                steps: 6,
                sample_method: "euler".to_string(),
                scheduler: "beta".to_string(),
                flow_shift: Some(12.0),
                lora: vec![plugin_media_gen_engine::engine::VideoLoraRef {
                    path: "minimax_h3_turbo_lora.safetensors".to_string(),
                    multiplier: 0.8,
                }],
            }),
            refined: false,
        },
    );
    assert!(
        dir.join("last_video_req.json").is_file(),
        "файл памяти записан рядом с клипами"
    );
    // «Рестарт»: оперативка очищена, файл на диске остался.
    lock_last_video().take();
    let restored = last_video_request(&session).expect("память дочитана с диска");
    assert_eq!(restored.seed, 424242);
    assert_eq!(restored.refmod_slug.as_deref(), Some("vlad_main"));
    assert_eq!(restored.ref_audio_paths, vec!["C:/card/voice.wav"]);
    assert!(!restored.refined);
    // План драфта переживает диск (2.3 Euler-PRP): рефайн реплеит план,
    // зафиксированный на момент генерации, а не текущий каталог.
    let plan = restored.draft_plan.expect("план драфта дочитан с диска");
    assert_eq!(plan.steps, 6);
    assert_eq!(plan.sample_method, "euler");
    assert_eq!(plan.scheduler, "beta");
    assert_eq!(plan.flow_shift, Some(12.0));
    assert_eq!(plan.lora.len(), 1, "turbo-лора плана сохранена");
    assert!((plan.lora[0].multiplier - 0.8).abs() < f32::EPSILON);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Клиентский сид: положительный (CLI -s), уникален между вызовами
/// (replay-рефайн требует, чтобы разные драфты имели разные сиды).
#[test]
fn client_seed_positive_and_varies() {
    let s1 = client_seed();
    let s2 = client_seed();
    assert!(s1 > 0, "сид положительный: {}", s1);
    assert!(s2 > 0);
    assert_ne!(s1, s2, "сиды двух прогонов различаются");
}

/// E2E (#[ignore], запуск по явной просьбе владельца — GPU-минуты): видео по
/// RefMod-карточке чистым Ref2VA БЕЗ лор. Гейты (зафиксированы до прогона):
/// тул вернул [VIDEO_SAVED ...]; в логе refs>0 и ref_image_size_max=true.
/// Подготовка: положить 2–3 sample-PNG персонажа (датасет malcolmrey/samples)
/// в temp/e2e_refmod_src/ — тест сам соберёт карточку "e2e_char" (даунскейл
/// 1024/32px) и удалит её после прогона.
#[test]
#[ignore]
fn e2e_refmod_card_video_without_loras() {
    // Путь от корня репо через CARGO_MANIFEST_DIR: cwd прогона — src-tauri,
    // а sample-кадры кладутся в <repo>/temp/e2e_refmod_src.
    let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("temp")
        .join("e2e_refmod_src");
    let sources: Vec<std::path::PathBuf> = match std::fs::read_dir(&src_dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("png")) == Some(true)
            })
            .collect(),
        Err(_) => panic!(
            "E2E-подготовка: нет {}. Положи туда 2–3 sample-PNG персонажа \
             (датасет malcolmrey/samples, HF) и запусти тест снова.",
            src_dir.display()
        ),
    };
    assert!(!sources.is_empty(), "в {} нет PNG", src_dir.display());

    let card = crate::infra::tools::refmod::save_refmod_card(
        "e2e_char",
        "E2E персонаж",
        "тестовая карточка из сэмплов malcolmrey",
        &sources,
    )
    .expect("карточка собирается с даунскейлом 1024/32px")
    .0;
    let registry = ImageArtifactRegistry::new();
    let ctx = test_ctx(Some(&registry));
    let result = execute_video_tool(
        "generate_video",
        &serde_json::json!({
            "prompt_en": "The person smiles and waves their hand. Cinematic lighting, smooth motion. No subtitles, no captions, no on-screen text.",
            "refmod": card.slug,
            "seconds": 4
        }),
        &ctx,
        &[],
    )
    .expect("generate_video обрабатывается");

    let output = result.expect("генерация успешна");
    assert!(
        extract_saved_video_id(&output).is_some(),
        "тул вернул маркер видео: {}",
        output
    );
    assert!(
        !output.contains(".safetensors"),
        "лор в refmod-прогоне нет: {}",
        output
    );
    // Тестовая карточка — артефакт прогона, не пользовательские данные: убираем.
    let _ = std::fs::remove_dir_all(crate::infra::tools::refmod::refmods_dir().join(&card.slug));
}
