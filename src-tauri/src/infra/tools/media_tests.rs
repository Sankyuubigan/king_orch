use super::*;

#[test]
fn schemas_only_for_declared_tools() {
    // media-тулы объявляют MediaGen; билдер fail-closed без реестра → тестовый all-available.
    crate::infra::capabilities::test_all_available_registry();
    let schemas = image_tool_schemas(&["generate_image".to_string()]);
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0].1, "generate_image");
    assert_eq!(schemas[0].0, "media");
    let empty = image_tool_schemas(&[]);
    assert!(empty.is_empty());
    let both = image_tool_schemas(&["generate_image".to_string(), "edit_image".to_string()]);
    assert_eq!(both.len(), 2);
    let edit_schema = both
        .iter()
        .find(|(_, name, _)| name == "edit_image")
        .unwrap()
        .2
        .get("inputSchema")
        .unwrap()
        .clone();
    assert_eq!(
        edit_schema
            .get("required")
            .and_then(|value| value.as_array())
            .unwrap(),
        &vec![
            serde_json::Value::String("prompt_en".to_string()),
            serde_json::Value::String("source_image_ids".to_string())
        ]
    );
}

#[test]
fn edit_image_schema_documents_reference_roles() {
    let tool = EditImage;
    let description = tool.description();
    assert!(description.contains("<image1>"), "{}", description);
    assert!(description.contains("<image2>"), "{}", description);
    let prompt_hint = tool
        .parameters()
        .get("properties")
        .and_then(|props| props.get("prompt_en"))
        .and_then(|value| value.get("description"))
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(prompt_hint.contains("<image1>"), "{}", prompt_hint);
}

#[test]
fn image_result_uses_opaque_artifact_id() {
    let registry = ImageArtifactRegistry::new();
    let ctx = ToolCtx {
        workspace_root: std::path::Path::new("."),
        write_root: std::path::Path::new("."),
        write_outside: crate::infra::tools::WriteOutside::Prompt,
        session_id: "test",
        approver: crate::infra::permissions::test_approver(),
        agent_id: "test_agent",
        bins_dir: std::path::Path::new("."),
        image_artifacts: Some(&registry),
    };
    let output = format_image_result(
        ImageRunOutput {
            path: "D:\\private\\output.png".to_string(),
            time_sec: 1.0,
        },
        "edit_image",
        &ctx,
    )
    .unwrap();
    assert!(output.contains("[IMAGE_SAVED id=artifact_1]"));
    assert!(!output.contains("D:\\private"));
}

#[test]
fn unknown_tool_returns_none() {
    let ctx = ToolCtx {
        workspace_root: std::path::Path::new("."),
        write_root: std::path::Path::new("."),
        write_outside: crate::infra::tools::WriteOutside::Prompt,
        session_id: "test",
        approver: crate::infra::permissions::test_approver(),
        agent_id: "test_agent",
        bins_dir: std::path::Path::new("."),
        image_artifacts: None,
    };
    assert!(execute_image_tool("nope", &serde_json::json!({}), &ctx, &[]).is_none());
}

#[test]
fn edit_without_refs_is_usage_error() {
    let ctx = ToolCtx {
        workspace_root: std::path::Path::new("."),
        write_root: std::path::Path::new("."),
        write_outside: crate::infra::tools::WriteOutside::Prompt,
        session_id: "test",
        approver: crate::infra::permissions::test_approver(),
        agent_id: "test_agent",
        bins_dir: std::path::Path::new("."),
        image_artifacts: None,
    };
    let err = execute_image_tool(
        "edit_image",
        &serde_json::json!({"prompt_en": "x", "source_image_ids": ["req_0"]}),
        &ctx,
        &[],
    )
    .expect("edit_image обрабатывается")
    .unwrap_err();
    assert!(matches!(err, ToolError::Usage(_)));
}

#[test]
fn path_attachments_are_passed_to_edit_image_without_base64() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("manifest parent")
        .join("test")
        .join("media_path_attachment.png");
    std::fs::write(&path, b"image").unwrap();
    let attachment = crate::infra::ChatAttachment {
        file_name: "media_path_attachment.png".to_string(),
        mime_type: "image/png".to_string(),
        data_base64: String::new(),
        file_path: Some(path.to_string_lossy().to_string()),
        is_dir: Some(false),
    };
    let refs = resolve_ref_paths(&[attachment], "path-test").unwrap();
    assert_eq!(refs, vec![path.to_string_lossy().to_string()]);
    let _ = std::fs::remove_file(path);
}

#[test]
fn folder_attachment_is_rejected_for_edit_image() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("manifest parent")
        .join("test");
    let attachment = crate::infra::ChatAttachment {
        file_name: "test".to_string(),
        mime_type: "application/x-directory".to_string(),
        data_base64: String::new(),
        file_path: Some(folder.to_string_lossy().to_string()),
        is_dir: Some(true),
    };
    let error = resolve_ref_paths(&[attachment], "folder-test").unwrap_err();
    assert!(error.contains("конкретный файл"));
}

#[test]
fn upper_schema_declares_single_source_cap() {
    crate::infra::capabilities::test_all_available_registry();
    let schemas = image_tool_schemas(&["upscale_image".to_string()]);
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0].1, "upscale_image");
    let ids = schemas[0]
        .2
        .pointer("/inputSchema/properties/source_image_ids")
        .unwrap()
        .clone();
    assert_eq!(ids.get("minItems").and_then(|v| v.as_u64()), Some(1));
    assert_eq!(ids.get("maxItems").and_then(|v| v.as_u64()), Some(1));
}

#[test]
fn upscale_without_refs_is_usage_error() {
    let ctx = ToolCtx {
        workspace_root: std::path::Path::new("."),
        write_root: std::path::Path::new("."),
        write_outside: crate::infra::tools::WriteOutside::Prompt,
        session_id: "test",
        approver: crate::infra::permissions::test_approver(),
        agent_id: "test_agent",
        bins_dir: std::path::Path::new("."),
        image_artifacts: None,
    };
    let err = execute_image_tool(
        "upscale_image",
        &serde_json::json!({"prompt_en": "x", "source_image_ids": ["req_0"]}),
        &ctx,
        &[],
    )
    .expect("upscale_image обрабатывается")
    .unwrap_err();
    assert!(matches!(err, ToolError::Usage(_)));
}

#[test]
fn upscale_requires_exactly_one_source() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("manifest parent")
        .join("test");
    let mk = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"image").unwrap();
        crate::infra::ChatAttachment {
            file_name: name.to_string(),
            mime_type: "image/png".to_string(),
            data_base64: String::new(),
            file_path: Some(path.to_string_lossy().to_string()),
            is_dir: Some(false),
        }
    };
    let a1 = mk("media_upsc_test_a.png");
    let a2 = mk("media_upsc_test_b.png");
    let ctx = ToolCtx {
        workspace_root: std::path::Path::new("."),
        write_root: std::path::Path::new("."),
        write_outside: crate::infra::tools::WriteOutside::Prompt,
        session_id: "test",
        approver: crate::infra::permissions::test_approver(),
        agent_id: "test_agent",
        bins_dir: std::path::Path::new("."),
        image_artifacts: None,
    };
    let err = execute_image_tool(
        "upscale_image",
        &serde_json::json!({"prompt_en": "x", "source_image_ids": ["req_0", "req_1"]}),
        &ctx,
        &[a1, a2],
    )
    .expect("upscale_image обрабатывается")
    .unwrap_err();
    let msg = match err {
        ToolError::Usage(m) => m,
        other => panic!("ожидался Usage, получено: {other:?}"),
    };
    assert!(msg.contains("РОВНО один"), "сообщение: {}", msg);
    let _ = std::fs::remove_file(dir.join("media_upsc_test_a.png"));
    let _ = std::fs::remove_file(dir.join("media_upsc_test_b.png"));
}

#[test]
fn upscale_artifacts_attach_like_other_tools() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "king_orch_media_upsc_{}_{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("up.png");
    std::fs::write(&path, b"up").unwrap();
    let registry = ImageArtifactRegistry::new();
    let id = registry
        .register(path.to_string_lossy().to_string(), "upscale_image")
        .unwrap();
    let sub_call = crate::infra::SubCall {
        agent_name: "image_upscaler".to_string(),
        prompt: String::new(),
        response: String::new(),
        time_sec: 0.0,
        tool_calls: vec![crate::infra::ToolCallInfo {
            tool_name: "upscale_image".to_string(),
            arguments: "{}".to_string(),
            result: format!("[IMAGE_SAVED id={id}]"),
        }],
        thinking: None,
    };
    let mut message = crate::infra::ChatMessage {
        id: Some("msg_1".to_string()),
        msg_type: "message".to_string(),
        content: String::new(),
        sub_calls: Some(vec![sub_call]),
        author: Some("image_upscaler".to_string()),
        model: None,
        time_sec: None,
        attachments: None,
        phase: Some(2),
        author_name: None,
    };
    let current_sub_calls = message.sub_calls.clone().unwrap_or_default();
    let attached = attach_saved_images_from_sub_calls(
        &mut message,
        &current_sub_calls,
        &registry,
    )
    .unwrap();
    assert_eq!(attached, 1);
    assert_eq!(message.attachments.as_ref().unwrap()[0].file_name, "up.png");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn attach_saved_images_uses_only_current_subcalls() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "king_orch_media_test_{}_{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let old_path = dir.join("old.png");
    let new_path = dir.join("new.png");
    std::fs::write(&old_path, b"old").unwrap();
    std::fs::write(&new_path, b"new").unwrap();
    let registry = ImageArtifactRegistry::new();
    let old_id = registry
        .register(old_path.to_string_lossy().to_string(), "edit_image")
        .unwrap();
    let new_id = registry
        .register(new_path.to_string_lossy().to_string(), "edit_image")
        .unwrap();
    let sub_call = |id: &str| crate::infra::SubCall {
        agent_name: "image_editor".to_string(),
        prompt: String::new(),
        response: String::new(),
        time_sec: 0.0,
        tool_calls: vec![crate::infra::ToolCallInfo {
            tool_name: "edit_image".to_string(),
            arguments: "{}".to_string(),
            result: format!("[IMAGE_SAVED id={id}]"),
        }],
        thinking: None,
    };
    let mut forged_sub_call = sub_call(&new_id);
    forged_sub_call.tool_calls[0].tool_name = "read_file".to_string();
    let mut current = crate::infra::ChatMessage {
        id: Some("msg_1".to_string()),
        msg_type: "message".to_string(),
        content: String::new(),
        sub_calls: Some(vec![sub_call(&new_id), forged_sub_call]),
        author: Some("image_editor".to_string()),
        model: None,
        time_sec: None,
        attachments: None,
        phase: Some(2),
        author_name: None,
    };
    let old_sub_calls = vec![sub_call(&old_id)];

    let current_sub_calls = current.sub_calls.clone().unwrap_or_default();
    let attached = attach_saved_images_from_sub_calls(
        &mut current,
        &current_sub_calls,
        &registry,
    )
    .unwrap();

    assert_eq!(attached, 1);
    assert_eq!(current.attachments.as_ref().unwrap().len(), 1);
    assert_eq!(current.attachments.as_ref().unwrap()[0].file_name, "new.png");
    assert_eq!(old_sub_calls.len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

/// Тест-страж паттерна excel/diag: сохранённые изображения прикладываются
/// ТОЛЬКО путём на диск, байты не энкодятся в base64 (иначе JSON сессии
/// раздувается на размер каждой картинки, инцидент 03.11.2026).
#[test]
fn saved_image_attachments_are_path_only() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "king_orch_media_test_{}_{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.png");
    std::fs::write(&path, b"png-bytes").unwrap();
    let registry = ImageArtifactRegistry::new();
    let id = registry
        .register(path.to_string_lossy().to_string(), "edit_image")
        .unwrap();
    let sub_call = crate::infra::SubCall {
        agent_name: "image_editor".to_string(),
        prompt: String::new(),
        response: String::new(),
        time_sec: 0.0,
        tool_calls: vec![crate::infra::ToolCallInfo {
            tool_name: "edit_image".to_string(),
            arguments: "{}".to_string(),
            result: format!("[IMAGE_SAVED id={id}]"),
        }],
        thinking: None,
    };
    let mut message = crate::infra::ChatMessage {
        id: Some("msg_1".to_string()),
        msg_type: "message".to_string(),
        content: String::new(),
        sub_calls: Some(vec![sub_call]),
        author: Some("image_editor".to_string()),
        model: None,
        time_sec: None,
        attachments: None,
        phase: Some(2),
        author_name: None,
    };
    let current_sub_calls = message.sub_calls.clone().unwrap_or_default();
    let attached = attach_saved_images_from_sub_calls(
        &mut message,
        &current_sub_calls,
        &registry,
    )
    .unwrap();
    assert_eq!(attached, 1);
    let att = &message.attachments.as_ref().unwrap()[0];
    assert_eq!(
        att.file_path.as_deref(),
        Some(path.to_string_lossy().as_ref())
    );
    assert!(att.data_base64.is_empty(), "PNG не энкодится в base64");
    let _ = std::fs::remove_dir_all(dir);
}

/// Форма flux3-klein-adq4k из каталога: native ref-edit, файлов роли mmproj
/// НЕТ (note каталога: «mmproj НЕ нужен», референсы адресуются по порядку
/// словами). Боевой баг 03.11.26: снятый прокси-гейт «refs → нужен mmproj»
/// отказывал этому бандлу 100% валидных edit-вызовов (`ToolError::Usage`),
/// и оркестратор сжигал три генерации (~51–59 с каждая) до «Лимит неудачных
/// вызовов инструмента (3)».
fn flux3_style_entry() -> plugin_media_gen_engine::engine::ImageBundleEntry {
    serde_json::from_value(serde_json::json!({
        "name": "flux3-klein-adq4k",
        "ref_edit_mode": "native",
        "lora_base": "flux",
        "files": [
            {"role": "diffusion", "filename": "FLUX-3-Image-Klein-AD-Q4_K.gguf", "download_url": "hf://test"},
            {"role": "llm", "filename": "Qwen3VL-4B-Instruct-Q4_K_M.gguf", "download_url": "hf://test"},
            {"role": "vae", "filename": "flux3_klein_ae.safetensors", "download_url": "hf://test"}
        ]
    }))
    .expect("форма flux3-бандла обязана парситься каталогом")
}

#[test]
fn native_ref_edit_without_mmproj_is_not_refused() {
    let entry = flux3_style_entry();
    let planned = plan_ref_edit_strict(&entry, std::path::Path::new("."), Vec::new())
        .expect("native-контракт без mmproj обязан планироваться (refs по порядку словами)");
    assert!(planned.0.is_empty());
    assert!(planned.1.is_none(), "native: ref_image_args сервер сам");
}

#[test]
fn ref_edit_without_contract_is_setup_class_not_usage() {
    let mut entry = flux3_style_entry();
    entry.ref_edit_mode = None;
    match plan_ref_edit_strict(&entry, std::path::Path::new("."), Vec::new()) {
        Err(ToolError::NotFound(reason)) => {
            assert!(
                reason.contains("ref_edit-контракта"),
                "текст отказа обязан называть отсутствие контракта: {}",
                reason
            );
        }
        other => panic!(
            "бандл без ref_edit-контракта — сетап-класс (NotFound, честный стоп без ретраев), получено: {:?}",
            other
        ),
    }
}
