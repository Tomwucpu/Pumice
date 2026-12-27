use std::fs;

use pumice_storage::*;

#[test]
fn workspace_session_is_backward_compatible_and_round_trips() {
    let legacy: Settings = serde_json::from_str(r#"{"appearance":"dark"}"#).unwrap();
    assert_eq!(legacy.workspace_session, WorkspaceSessionSettings::default());
    let mut settings: Settings = serde_json::from_str(
        r#"{"workspace_session":{"left_tabs":["甲.md"],"right_tabs":["乙.md"],"active_right":0}}"#,
    ).unwrap();
    assert_eq!(settings.workspace_session.clamped_split_ratio(), 50.0);
    let serialized = serde_json::to_string(&settings).unwrap();
    let restored: Settings = serde_json::from_str(&serialized).unwrap();
    assert_eq!(settings.workspace_session, restored.workspace_session);
    for (ratio, expected) in [(0.0, 26.0), (100.0, 74.0), (f32::NAN, 50.0)] {
        settings.workspace_session.split_ratio = ratio;
        assert_eq!(settings.workspace_session.clamped_split_ratio(), expected);
    }
}

#[test]
fn stale_save_preserves_external_changes_and_bom_round_trips() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("文档.md");
    let first = write_document(&path, "甲\r\n乙", true, None).unwrap();
    assert_eq!(read_document(&path).unwrap().source, "甲\r\n乙");
    assert!(read_document(&path).unwrap().bom);
    fs::write(&path, b"external").unwrap();
    assert!(write_document(&path, "editor", true, Some(first)).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"external");
}

#[test]
fn pending_image_survives_first_save_and_moves_on_save_as() {
    let temp = tempfile::tempdir().unwrap();
    let staged_path = temp.path().join("staged.png");
    let bytes = b"image bytes";
    fs::write(&staged_path, bytes).unwrap();
    let hash: String = digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let pending = PendingPicture {
        name: format!("pumice-{hash}.png"),
        staged_path,
        directory: "./${filename}.assets".to_owned(),
    };
    let source = format!("![图](<{}>) ![手写](image.png)\n", pending.target());
    let path = temp.path().join("中文 (笔记).md");
    let settings = ImageSettings::default();
    let prepared = prepare_pictures(&source, None, &path, &[pending.clone()], &settings).unwrap();
    assert!(prepared.ends_with(" ![手写](image.png)\n"));
    let target = &pumice_core::Markdown::parse(&prepared).pictures[0].target;
    let resolved = picture_path(Some(&path), &[], target).unwrap();
    assert_eq!(
        resolved,
        temp.path().join("中文 (笔记).assets").join(&pending.name)
    );
    assert_eq!(fs::read(resolved).unwrap(), bytes);
    let new = temp.path().join("新文档.md");
    let migrated = prepare_pictures(&prepared, Some(&path), &new, &[], &settings).unwrap();
    assert!(migrated.ends_with(" ![手写](image.png)\n"));
    let target = &pumice_core::Markdown::parse(&migrated).pictures[0].target;
    assert_eq!(
        picture_path(Some(&new), &[], target).unwrap(),
        temp.path().join("新文档.assets").join(pending.name)
    );
}

#[test]
fn typora_directory_overrides_reference_only_if_enabled() {
    let source = "---\ntypora-copy-images-to: '../图片/${filename}'\n---\n".to_owned();
    let mut settings = ImageSettings {
        mode: ImageMode::Reference,
        ..ImageSettings::default()
    };
    assert_eq!(settings.directory_for(&source, false), (None, None));
    assert!(settings.directory_for(&source, true).0.is_some());
    settings.allow_typora = true;
    assert_eq!(
        settings.directory_for(&source, false).0,
        Some("../图片/${filename}".to_owned())
    );
    let (fallback, warning) =
        settings.directory_for("---\ntypora-copy-images-to: upload\n---\n", false);
    assert!(fallback.is_none());
    assert!(warning.is_some());
}

#[test]
fn settings_keep_table_widths_and_tolerate_missing_field() {
    use pumice_storage::Settings;

    let mut settings = Settings::default();
    settings
        .table_widths
        .insert(r"C:/notes/a.md#0".to_owned(), vec![120., 180.5]);
    let json = serde_json::to_string(&settings).unwrap();
    let restored: Settings = serde_json::from_str(&json).unwrap();
    assert_eq!(
        restored.table_widths.get(r"C:/notes/a.md#0"),
        Some(&vec![120., 180.5])
    );

    // 旧版 settings.json 没有 table_widths 和 markdown，仍要能读出来。
    let legacy: Settings = serde_json::from_str("{\"appearance\":\"dark\"}").unwrap();
    assert!(legacy.table_widths.is_empty());
    assert_eq!(legacy.markdown, MarkdownSettings::default());
    assert!(!legacy.markdown.enable_highlight);
    assert!(!legacy.markdown.enable_superscript);
    assert!(!legacy.markdown.enable_subscript);
    assert!(legacy.markdown.enable_inline_math);
    assert_eq!(
        legacy.markdown.auto_numbering_for_math,
        pumice_storage::MathAutoNumbering::None
    );
    assert!(!legacy.markdown.allow_physics_conflict);

    // 既有显式关闭的行内公式配置不得被默认值覆盖。
    let legacy_inline_off: Settings =
        serde_json::from_str("{\"markdown\":{\"enable_inline_math\":false}}").unwrap();
    assert!(!legacy_inline_off.markdown.enable_inline_math);

    let mut custom = Settings::default();
    custom.markdown = MarkdownSettings {
        enable_highlight: true,
        enable_superscript: true,
        enable_subscript: false,
        enable_inline_math: true,
        auto_numbering_for_math: pumice_storage::MathAutoNumbering::All,
        allow_physics_conflict: true,
        ..MarkdownSettings::default()
    };
    let custom_json = serde_json::to_string(&custom).unwrap();
    let restored_custom: Settings = serde_json::from_str(&custom_json).unwrap();
    assert_eq!(restored_custom.markdown, custom.markdown);
}

#[test]
fn root_relative_preview_uses_yaml_root() {
    // 根相对图片按站点目录解码，普通相对路径继续使用原有解析。
    let temp = tempfile::tempdir().unwrap();
    let doc = temp.path().join("样本.md");
    let yaml = "title: 测试\ntypora-root-url: site\n";
    assert_eq!(typora_root_picture(&doc, yaml, "/img/a%20b.jpg"), Some(temp.path().join("site/img/a b.jpg")));
    assert!(typora_root_picture(&doc, yaml, "img/a.jpg").is_none());
    assert!(typora_root_picture(&doc, yaml, "//cdn.example/a.jpg").is_none());
}

#[test]
fn typora_picture_source_resolves_local_remote_and_data_uris() {
    let temp = tempfile::tempdir().unwrap();
    let assets = temp.path().join("note.assets");
    fs::create_dir_all(&assets).unwrap();
    let spaced = assets.join("图 1.png");
    fs::write(&spaced, b"png").unwrap();
    let doc = temp.path().join("note.md");

    // 相对路径（含 %20 编码、反斜杠与 #fragment）
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &[], "note.assets/%E5%9B%BE%201.png#center"),
        Some(ResolvedPicture::Local(spaced.clone()))
    );
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &[], r".\note.assets\图 1.png"),
        Some(ResolvedPicture::Local(spaced.clone()))
    );

    // Windows 绝对路径与 Typora 双斜杠 file:// 路径
    let abs_str = spaced.to_string_lossy().into_owned();
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &[], &abs_str),
        Some(ResolvedPicture::Local(spaced.clone()))
    );
    let file_two_slash = format!("file://{}", abs_str.replace('\\', "/"));
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &[], &file_two_slash),
        Some(ResolvedPicture::Local(spaced.clone()))
    );

    // 远程 URL 与协议相对 URL
    assert_eq!(
        resolve_picture_source(None, None, &[], "https://example.com/a.png"),
        Some(ResolvedPicture::Remote("https://example.com/a.png".to_owned()))
    );
    assert_eq!(
        resolve_picture_source(None, None, &[], "//cdn.example.com/a.png"),
        Some(ResolvedPicture::Remote("https://cdn.example.com/a.png".to_owned()))
    );

    // data: base64 URI
    assert_eq!(
        resolve_picture_source(None, None, &[], "data:image/png;base64,SGVsbG8="),
        Some(ResolvedPicture::DataUri {
            mime: "image/png".to_owned(),
            bytes: b"Hello".to_vec(),
        })
    );
}

#[test]
fn image_rules_respect_assets_folder_local_and_web_toggles() {
    let source = "---\ntypora-copy-images-to: './custom'\n---\n";
    let mut settings = ImageSettings {
        mode: ImageMode::AssetsFolder,
        ..ImageSettings::default()
    };
    assert_eq!(
        settings.directory_for(source, false),
        (Some("./assets".to_owned()), None)
    );
    assert_eq!(settings.directory_for_web(source), (None, None));

    // 关闭本地规则后，即使开启 YAML 目录覆盖，本地图片也不再复制；剪贴板位图仍落盘。
    settings.allow_typora = true;
    settings.apply_to_local = false;
    assert_eq!(settings.directory_for(source, false), (None, None));
    assert_eq!(
        settings.directory_for(source, true),
        (Some("./custom".to_owned()), None)
    );

    // 开启网络规则后，网络图片按当前规则或 YAML 覆盖确定目录。
    settings.apply_to_web = true;
    assert_eq!(
        settings.directory_for_web(source),
        (Some("./custom".to_owned()), None)
    );
    settings.allow_typora = false;
    assert_eq!(
        settings.directory_for_web(source),
        (Some("./assets".to_owned()), None)
    );
    settings.mode = ImageMode::Reference;
    assert_eq!(settings.directory_for_web(source), (None, None));
}

#[test]
fn format_image_reference_follows_syntax_preferences() {
    let temp = tempfile::tempdir().unwrap();
    let doc = temp.path().join("docs").join("笔记.md");
    let child = temp.path().join("docs").join("note.assets").join("图 1 (a).png");
    let parent = temp.path().join("shared").join("cover.png");

    // 默认：相对路径 + ./ + 不转义（需要时以 <...> 包裹）
    let mut s = ImageSettings::default();
    let rel_child = format_image_reference(Some(&doc), &child, &s).unwrap();
    assert_eq!(rel_child, "./note.assets/图 1 (a).png");
    assert_eq!(
        format_image_markdown_destination(&rel_child),
        "<./note.assets/图 1 (a).png>"
    );

    // 上级路径不加 ./ 前缀
    let rel_parent = format_image_reference(Some(&doc), &parent, &s).unwrap();
    assert_eq!(rel_parent, "../shared/cover.png");
    assert_eq!(
        format_image_markdown_destination(&rel_parent),
        "../shared/cover.png"
    );

    // 关闭 ./ 前缀
    s.add_dot_slash = false;
    assert_eq!(
        format_image_reference(Some(&doc), &child, &s).unwrap(),
        "note.assets/图 1 (a).png"
    );

    // 开启自动转义 URL（无需尖括号）
    s.add_dot_slash = true;
    s.auto_escape_url = true;
    let escaped = format_image_reference(Some(&doc), &child, &s).unwrap();
    assert_eq!(escaped, "./note.assets/%E5%9B%BE%201%20%28a%29.png");
    assert_eq!(format_image_markdown_destination(&escaped), escaped);

    // 关闭相对路径优先 → 回退 file:/// URL
    s.prefer_relative_path = false;
    let abs = format_image_reference(Some(&doc), &child, &s).unwrap();
    assert!(abs.starts_with("file:///"));
}

#[test]
fn prepare_pictures_strips_or_keeps_angles_per_escape_setting() {
    let temp = tempfile::tempdir().unwrap();
    let staged_path = temp.path().join("staged.png");
    let bytes = b"img-data";
    fs::write(&staged_path, bytes).unwrap();
    let hash: String = digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    let pending = PendingPicture {
        name: format!("pumice-{hash}.png"),
        staged_path,
        directory: "./${filename}.assets".to_owned(),
    };
    let source = format!("![图](<{}>)", pending.target());
    let path = temp.path().join("中文 (笔记).md");

    // 关闭转义且目录含空格与括号 → 保留 <...>
    let unescaped = ImageSettings::default();
    let out1 = prepare_pictures(&source, None, &path, &[pending.clone()], &unescaped).unwrap();
    assert_eq!(
        out1,
        format!("![图](<./中文 (笔记).assets/{}>)", pending.name)
    );

    // 开启转义且关闭 ./ 前缀 → 剥离 <...> 并 percent-encode
    let escaped = ImageSettings {
        add_dot_slash: false,
        auto_escape_url: true,
        ..ImageSettings::default()
    };
    let out2 = prepare_pictures(&source, None, &path, &[pending.clone()], &escaped).unwrap();
    assert_eq!(
        out2,
        format!(
            "![图](%E4%B8%AD%E6%96%87%20%28%E7%AC%94%E8%AE%B0%29.assets/{})",
            pending.name
        )
    );
}
