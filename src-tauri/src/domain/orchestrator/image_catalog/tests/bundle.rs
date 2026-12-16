//! Маркер активного бандла, сборка меди-блока и ветка базы.
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026) без изменений.

use super::*;
use crate::domain::agent_manager::AgentProfile;

    /// Уникальная temp-подпапка теста (паттерн media_lora_tests: pid + метка
    /// + наносекунды — параллельные тесты и повторные прогоны не пересекаются).
    fn marker_sandbox(tag: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "image_catalog_marker_{}_{tag}_{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp-папка создана");
        dir
    }

    fn stub_bundle_files(dir: &std::path::Path, entry: &crate::infra::ImageBundleEntry) {
        for file in &entry.files {
            std::fs::write(dir.join(&file.filename), b"stub").expect("файл-заглушка записан");
        }
    }

    /// M1: маркер содержит имя бандла и base (record-факт, а не инструкция).
    #[test]
    fn marker_facts_contain_bundle_name_and_base() {
        let entry: crate::infra::ImageBundleEntry = serde_json::from_str(
            r#"{"name":"krea2-test-q4km","label":"Krea 2 Test","lora_base":"krea2",
                "ref_edit_mode":"edit_lora","ref_edit_lora":"krea2_identity_edit_v2_r128",
                "ref_edit_preset":"krea2_edit","ref_edit_lora_strength":1.0,
                "files":[{"role":"diffusion","filename":"krea2-test.gguf","download_url":"https://example.invalid/krea2.gguf"}]}"#,
        )
        .expect("синтетический бандл разобран");
        let facts = ActiveBundleFacts::from_entry(&entry);
        assert!(facts.marker.contains("bundle=krea2-test-q4km"), "{}", facts.marker);
        assert!(facts.marker.contains("base=krea2"), "{}", facts.marker);
        assert!(facts.marker.contains("ref_edit=edit_lora"), "{}", facts.marker);
        // SSOT: описание identity-лоры берётся из каталога, без дублей в коде.
        assert!(
            facts.marker.contains("krea2_identity_edit_v2_r128"),
            "{}",
            facts.marker
        );
    }

    /// M1: native-режим (Qwen) — факт без ссылок на identity-лору.
    #[test]
    fn marker_facts_native_mode_recorded() {
        let entry: crate::infra::ImageBundleEntry = serde_json::from_str(
            r#"{"name":"qwen-test-turbo","lora_base":"qwen","ref_edit_mode":"native",
                "files":[{"role":"diffusion","filename":"qwen-test.gguf","download_url":"https://example.invalid/qwen.gguf"}]}"#,
        )
        .expect("синтетический бандл разобран");
        let facts = ActiveBundleFacts::from_entry(&entry);
        assert!(facts.marker.contains("bundle=qwen-test-turbo"), "{}", facts.marker);
        assert!(facts.marker.contains("base=qwen"), "{}", facts.marker);
        assert!(facts.marker.contains("ref_edit=native"), "{}", facts.marker);
        assert_eq!(facts.base, "qwen");
        assert_eq!(facts.ref_edit, "native");
    }

    /// PRP F5 §6: кастомный бандл — маркер показывает известные поля,
    /// факты не выдумываются (base=-, ref_edit=нет).
    #[test]
    fn marker_facts_unknown_base_is_recorded_not_invented() {
        let entry: crate::infra::ImageBundleEntry = serde_json::from_str(
            r#"{"name":"custom-bundle","files":[{"role":"diffusion","filename":"custom.gguf","download_url":"https://example.invalid/custom.gguf"}]}"#,
        )
        .expect("синтетический бандл разобран");
        let facts = ActiveBundleFacts::from_entry(&entry);
        assert!(facts.marker.contains("base=-"), "{}", facts.marker);
        assert!(facts.marker.contains("ref_edit=нет"), "{}", facts.marker);
        assert_eq!(facts.base, "-");
        assert_eq!(facts.ref_edit, "нет");
    }

    /// M1: пустой конфиг (выбор не задан) на папке без скачанных файлов —
    /// `None`, без паники; после докачки файлов дефолта — маркер собирается.
    #[test]
    fn marker_resolves_default_bundle_and_requires_files() {
        let dir = marker_sandbox("default");
        // Ни один файл не скачан → None (fail-soft).
        assert!(
            marker_facts_from_selection(None, &dir).is_none(),
            "пустой бандл-каталог не должен давать маркер"
        );
        let default = crate::infra::default_bundle_entry().expect("каталог содержит дефолт");
        stub_bundle_files(&dir, &default);
        let facts = marker_facts_from_selection(None, &dir).expect("файлы на месте");
        assert_eq!(facts.name, default.name);
        let expected_base = default.lora_base.clone().unwrap_or_else(|| "-".to_string());
        assert!(
            facts.marker.contains(&format!("base={}", expected_base)),
            "{}",
            facts.marker
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M1: несуществующий бандл в `selected_bundle` — None (не паника).
    #[test]
    fn marker_unknown_selected_bundle_is_none() {
        let dir = marker_sandbox("unknown_selected");
        assert!(marker_facts_from_selection(Some("net-takogo-bundle"), &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M1: файлы готовятся по выбранному бандлу — у krea2 свои файлы; если
    /// скачан только дефолтный qwen-набор, маркер krea2 не собирается.
    #[test]
    fn marker_requires_files_of_the_selected_bundle() {
        let dir = marker_sandbox("selected_krea2");
        let default = crate::infra::default_bundle_entry().expect("каталог содержит дефолт");
        stub_bundle_files(&dir, &default);
        let krea = crate::infra::bundle_by_name("krea2-turbo-q4km").expect("krea2 в каталоге");
        stub_bundle_files(&dir, &krea);
        let facts = marker_facts_from_selection(Some("krea2-turbo-q4km"), &dir)
            .expect("krea2-файлы на месте");
        assert_eq!(facts.name, "krea2-turbo-q4km");
        assert_eq!(facts.base, "krea2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M2: сборка меди-блока — маркер идёт СРАЗУ ПОСЛЕ каталога изображений
    /// (PRP F5 M1: «маркер идёт СРАЗУ ПОСЛЕ каталога»).
    #[test]
    fn media_prompt_block_appends_marker_after_catalog() {
        let facts: crate::infra::ImageBundleEntry = serde_json::from_str(
            r#"{"name":"qwen-test","lora_base":"qwen","ref_edit_mode":"native",
                "files":[{"role":"diffusion","filename":"qwen-test.gguf","download_url":"https://example.invalid/qwen.gguf"}]}"#,
        )
        .expect("синтетический бандл разобран");
        let facts = ActiveBundleFacts::from_entry(&facts);
        let block = media_prompt_block(
            "[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]\n- id=\"hist_01\"",
            Some(&facts.marker),
        );
        let catalog_pos = block.find("[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]").expect("каталог на месте");
        let marker_pos = block.find("[АКТИВНЫЙ БОНДЛ]").expect("маркер на месте");
        assert!(marker_pos > catalog_pos, "маркер после каталога: {}", block);
        assert!(
            block.contains("base=qwen"),
            "маркер просочился с базой: {}",
            block
        );
    }

    /// M2: маркер НЕ гейтится каталогом — бандл-факт полезен и без вложений
    /// в текущем ходе (история чата может содержать картинки).
    #[test]
    fn media_prompt_block_marker_alone_without_catalog() {
        let entry: crate::infra::ImageBundleEntry = serde_json::from_str(
            r#"{"name":"solo","lora_base":"krea2","ref_edit_mode":"edit_lora",
                "ref_edit_lora":"lora_x","ref_edit_preset":"preset_x",
                "files":[{"role":"diffusion","filename":"solo.gguf","download_url":"https://example.invalid/solo.gguf"}]}"#,
        )
        .expect("синтетический бандл разобран");
        let facts = ActiveBundleFacts::from_entry(&entry);
        let block = media_prompt_block("", Some(&facts.marker));
        assert_eq!(block, facts.marker, "без каталога маркер без пустых разделов");
        // И наоборот: ни каталога, ни маркера — пустой блок (не «\n\n» мусор).
        assert_eq!(media_prompt_block("", None), "");
        assert_eq!(media_prompt_block("CAT", None), "CAT");
    }

    /// Гейт маркера (FLUX 01.11.26): generate_image получает маркер, генератор
    /// без media-тулов — нет; edit/upscale входят в оба гейта (каталог+маркер),
    /// generate_video — только в каталог-гейт (маркер видео-агенту не менялся).
    #[test]
    fn agent_receives_bundle_marker_gates_by_image_tools() {
        fn profile(tools: &[&str]) -> AgentProfile {
            AgentProfile {
                id: "a".into(),
                name: "A".into(),
                description: String::new(),
                system_prompt: String::new(),
                mode: "worker".into(),
                mcp_servers: Vec::new(),
                subagents: Vec::new(),
                folder: None,
                tools: tools.iter().map(|s| s.to_string()).collect(),
                current_date: false,
                temperature: None,
                vision: false,
                think_budget_chars: None,
                disable_reasoning: false,
                require_tool_call: false,
                visible: true,
            }
        }
        let generator = profile(&["generate_image"]);
        let editor = profile(&["edit_image"]);
        let video = profile(&["generate_video"]);
        let plain = profile(&[]);
        assert!(agent_receives_bundle_marker(&generator));
        assert!(!agent_consumes_image_catalog(&generator));
        assert!(agent_receives_bundle_marker(&editor));
        assert!(agent_consumes_image_catalog(&editor));
        assert!(!agent_receives_bundle_marker(&video));
        assert!(agent_consumes_image_catalog(&video));
        assert!(!agent_receives_bundle_marker(&plain));
        assert!(!agent_consumes_image_catalog(&plain));
    }

    /// G7 (решение юзера 01.11.26): ветка активной базы инжектится файлом,
    /// некорректная base отсекается до join (traversal), отсутствующий файл —
    /// fail-soft (None + никакой части блока).
    #[test]
    fn branch_doc_block_reads_active_base_file_only() {
        let root = marker_sandbox("branch-docs");
        let dir = root.join("image-gen").join("backend").join("branches");
        std::fs::create_dir_all(&dir).expect("ветки-каталог создан");
        std::fs::write(dir.join("flux.md"), "# База FLUX\nАдресация словами.\n")
            .expect("ветка flux записана");

        let block = branch_doc_block_from(&root, "flux").expect("ветка flux найдена");
        assert!(block.starts_with("[ВЕТКА БАЗЫ: flux]\n"), "заголовок: {}", block);
        assert!(block.contains("Адресация словами"), "тело: {}", block);

        // Чужая/несуществующая база — блока нет (не содержимое другой базы).
        assert!(branch_doc_block_from(&root, "qwen").is_none());
        // Traversal и мусор отсекаются ДО join.
        assert!(branch_doc_block_from(&root, "../evil").is_none());
        assert!(branch_doc_block_from(&root, "").is_none());
        assert!(branch_doc_block_from(&root, "FLUX").is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// G7: единый сборщик — порядок каталог → маркер → ветка; без фактов
    /// (None) и без каталога — пусто/только ветка по наличию частей.
    #[test]
    fn full_media_block_orders_catalog_marker_branch() {
        let entry: crate::infra::ImageBundleEntry = serde_json::from_str(
            r#"{"name":"flux-test","lora_base":"flux","ref_edit_mode":"native",
                "files":[{"role":"diffusion","filename":"flux-test.gguf","download_url":"https://example.invalid/flux.gguf"}]}"#,
        )
        .expect("синтетический бандл разобран");
        let facts = ActiveBundleFacts::from_entry(&entry);
        // base=flux взят из бандла, файл ветки в раннем резолвере искать нельзя
        // (зависимость от машины) — порядок проверяем на части с маркером.
        let block = full_media_prompt_block("[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]\n- id=\"hist_01\"", Some(&facts));
        let catalog_pos = block.find("[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]").expect("каталог на месте");
        let marker_pos = block.find("[АКТИВНЫЙ БОНДЛ]").expect("маркер на месте");
        assert!(marker_pos > catalog_pos, "маркер после каталога: {}", block);
        // Ветка flux реально лежит в репо — в dev-чекоуте early-резолвер её
        // находит; если не находит (нет agents/) — блок просто без ветки.
        if let Some(branch_pos) = block.find("[ВЕТКА БАЗЫ: flux]") {
            assert!(branch_pos > marker_pos, "ветка после маркера: {}", block);
        }
        assert_eq!(full_media_prompt_block("", None), "", "без фактов — пусто");
    }
