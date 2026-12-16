//! Каталоги вложений-файлов: таблицы (xlsx/csv/tsv) и JSON.
//!
//! Перенесено из `image_catalog.rs` (декомпозиция 17.12.2026) без изменений.

use super::*;

    // ─────────────── F5 (29.10.26): маркер активного бандла ───────────────

    /// Каталог таблиц: xlsx/csv/tsv — с путями и origin; xls/xlsm — честная
    /// пометка «не поддерживается»; без таблиц — пустой блок.
    #[test]
    fn spreadsheet_files_prompt_lists_tables_and_rejects_old_formats() {
        let xlsx = ChatAttachment {
            file_name: "отчёт.xlsx".to_string(),
            mime_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Users\\user\\Desktop\\отчёт.xlsx".to_string()),
            is_dir: Some(false),
        };
        let csv = ChatAttachment {
            file_name: "данные.csv".to_string(),
            mime_type: "text/csv".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Downloads\\данные.csv".to_string()),
            is_dir: Some(false),
        };
        let old = ChatAttachment {
            file_name: "старый.xls".to_string(),
            mime_type: "application/vnd.ms-excel".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Downloads\\старый.xls".to_string()),
            is_dir: Some(false),
        };
        let png = attachment("картинка.png", "img");
        let all = vec![xlsx, csv, old, png];
        let current = message("msg_1", "user", "ход", all.clone());

        let media = RequestMedia::build(&all, &[current]);
        let prompt = media.spreadsheet_files_prompt();
        assert!(prompt.contains("file=\"отчёт.xlsx\""), "{prompt}");
        assert!(prompt.contains("path=C:\\Users\\user\\Desktop\\отчёт.xlsx"), "{prompt}");
        assert!(prompt.contains("origin=текущий запрос"), "{prompt}");
        assert!(prompt.contains("данные.csv"), "{prompt}");
        assert!(prompt.contains("НЕ ПОДДЕРЖИВАЮТСЯ"), "{prompt}");
        assert!(prompt.contains("старый.xls"), "{prompt}");
        assert!(!prompt.contains("картинка.png"), "не-таблицы не попадают в каталог: {prompt}");

        // Пустой набор — пустой блок (без мусорных заголовков).
        assert_eq!(RequestMedia::empty().spreadsheet_files_prompt(), "");
    }

    /// Каталог JSON-вложений: только .json-файлы с путём на диске; директории
    /// и не-json исключаются; пустой набор — пустая строка (не "[]").
    #[test]
    fn json_files_catalog_lists_only_json_file_attachments() {
        let case = ChatAttachment {
            file_name: "7тип - проверка.json".to_string(),
            mime_type: "application/json".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Users\\user\\Desktop\\7тип - проверка.json".to_string()),
            is_dir: Some(false),
        };
        let upper_ext = ChatAttachment {
            file_name: "ARCHIVE.JSON".to_string(),
            mime_type: "application/json".to_string(),
            data_base64: String::new(),
            file_path: Some("C:\\Downloads\\ARCHIVE.JSON".to_string()),
            is_dir: Some(false),
        };
        let dir = ChatAttachment {
            file_name: "папка.json".to_string(),
            mime_type: String::new(),
            data_base64: String::new(),
            file_path: Some("C:\\Downloads\\папка.json".to_string()),
            is_dir: Some(true),
        };
        let no_path = ChatAttachment {
            file_name: "внедрённый.json".to_string(),
            mime_type: "application/json".to_string(),
            data_base64: "e30=".to_string(),
            file_path: None,
            is_dir: Some(false),
        };
        let png = attachment("картинка.png", "img");
        let all = vec![case, upper_ext, dir, no_path, png];
        let current = message("msg_1", "user", "ход", all.clone());

        let media = RequestMedia::build(&all, &[current]);
        let catalog = media.json_files_catalog();
        assert!(
            catalog.contains("7тип - проверка.json"),
            "json-файл попадает в каталог: {catalog}"
        );
        assert!(
            catalog.contains("ARCHIVE.JSON"),
            "расширение без учёта регистра: {catalog}"
        );
        assert!(
            !catalog.contains("папка.json"),
            "директория исключается: {catalog}"
        );
        assert!(
            !catalog.contains("внедрённый.json"),
            "вложение без пути на диске исключается: {catalog}"
        );
        assert!(!catalog.contains("картинка.png"), "не-json исключается: {catalog}");

        // Пустой набор — пустая строка (тул трактует как «вложений нет»).
        assert_eq!(RequestMedia::empty().json_files_catalog(), "");
    }
