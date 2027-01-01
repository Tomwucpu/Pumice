use std::{fs, path::Path};

use pumice_storage::*;

#[test]
fn workspace_session_is_backward_compatible_and_round_trips() {
    let legacy: Settings = serde_json::from_str(r#"{"appearance":"dark"}"#).unwrap();
    assert_eq!(legacy.workspace_session, WorkspaceSessionSettings::default());
    let mut settings: Settings = serde_json::from_str(
        r#"{"workspace_session":{"left_tabs":["甲.md"],"right_tabs":["乙.md"],"active_right":0}}"#,
    )
    .unwrap();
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
fn typora_directory_supports_relative_and_windows_absolute_paths() {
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

    // 兼容 Windows 绝对路径（含未加引号或双引号反斜杠路径）。
    let abs_doc = "---\ntypora-copy-images-to: D:\\Shared\\Images\n---\n";
    assert_eq!(
        settings.directory_for(abs_doc, false),
        (Some(r"D:\Shared\Images".to_owned()), None)
    );
    let quoted_abs_doc = "---\ntypora-copy-images-to: \"D:\\Shared\\Images\"\n---\n";
    assert_eq!(
        settings.directory_for(quoted_abs_doc, false),
        (Some(r"D:\Shared\Images".to_owned()), None)
    );

    // 拒绝 upload 与 ipic。
    let (fallback, warning) =
        settings.directory_for("---\ntypora-copy-images-to: upload\n---\n", false);
    assert!(fallback.is_none());
    assert!(warning.is_some());
    let (fallback2, warning2) =
        settings.directory_for("---\ntypora-copy-images-to: ipic\n---\n", false);
    assert!(fallback2.is_none());
    assert!(warning2.is_some());
}

#[test]
fn typora_root_url_resolves_rooted_and_relative_paths_with_doc_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let site = temp.path().join("site");
    let site_img = site.join("img");
    let doc_dir = temp.path().join("posts");
    let doc_assets = doc_dir.join("local");
    fs::create_dir_all(&site_img).unwrap();
    fs::create_dir_all(&doc_assets).unwrap();

    let in_root = site_img.join("a b.jpg");
    let in_doc = doc_assets.join("only_doc.png");
    fs::write(&in_root, b"jpg").unwrap();
    fs::write(&in_doc, b"png").unwrap();

    let doc = doc_dir.join("样本.md");
    let yaml = "title: 测试\ntypora-root-url: ../site\n";
    assert_eq!(typora_root_dir(Some(&doc), Some(yaml)), Some(site.clone()));

    // `/img/...` 与无前导 `/` 相对路径均优先基于 root_dir 解析。
    assert_eq!(
        resolve_picture_source(Some(&doc), Some(yaml), "/img/a%20b.jpg"),
        Some(ResolvedPicture::Local(in_root.clone()))
    );
    assert_eq!(
        resolve_picture_source(Some(&doc), Some(yaml), "img/a%20b.jpg"),
        Some(ResolvedPicture::Local(in_root.clone()))
    );

    // 混合文档：相对路径在 root_dir 中不存在时回退至 doc_dir。
    assert_eq!(
        resolve_picture_source(Some(&doc), Some(yaml), "local/only_doc.png"),
        Some(ResolvedPicture::Local(in_doc))
    );

    // 宽松兼容双引号未转义 Windows 路径的 typora-root-url。
    let win_yaml = format!("typora-root-url: \"{}\"\n", site.display());
    assert_eq!(
        typora_root_dir(Some(&doc), Some(&win_yaml)),
        Some(site.clone())
    );
    // 兼容 wkfile:// 与 file:// 根目录。
    let wk_yaml = format!(
        "typora-root-url: wkfile:///{}\n",
        site.to_string_lossy().replace('\\', "/")
    );
    assert_eq!(typora_root_dir(Some(&doc), Some(&wk_yaml)), Some(site));
}

#[test]
fn typora_picture_source_resolves_local_hash_wkfile_unc_remote_and_data_uris() {
    let temp = tempfile::tempdir().unwrap();
    let hash_dir = temp.path().join("C#笔记");
    fs::create_dir_all(&hash_dir).unwrap();
    let hash_file = hash_dir.join("图#1.png");
    fs::write(&hash_file, b"png").unwrap();

    let assets = temp.path().join("note.assets");
    fs::create_dir_all(&assets).unwrap();
    let spaced = assets.join("图 1.png");
    fs::write(&spaced, b"png").unwrap();
    let doc = temp.path().join("note.md");

    // 含 `#` 目录与文件名 + `?query#fragment`
    assert_eq!(
        resolve_picture_source(Some(&doc), None, "./C#笔记/图#1.png?v=1#center"),
        Some(ResolvedPicture::Local(hash_file))
    );

    // 相对路径（含 %20 编码、反斜杠与 #fragment）
    assert_eq!(
        resolve_picture_source(Some(&doc), None, "note.assets/%E5%9B%BE%201.png#center"),
        Some(ResolvedPicture::Local(spaced.clone()))
    );
    assert_eq!(
        resolve_picture_source(Some(&doc), None, r".\note.assets\图 1.png"),
        Some(ResolvedPicture::Local(spaced.clone()))
    );

    // Windows 绝对路径、Typora 双斜杠 file:// 与 wkfile://
    let abs_str = spaced.to_string_lossy().into_owned();
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &abs_str),
        Some(ResolvedPicture::Local(spaced.clone()))
    );
    let file_two_slash = format!("file://{}", abs_str.replace('\\', "/"));
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &file_two_slash),
        Some(ResolvedPicture::Local(spaced.clone()))
    );
    let wkfile_uri = format!("wkfile:///{}", abs_str.replace('\\', "/"));
    assert_eq!(
        resolve_picture_source(Some(&doc), None, &wkfile_uri),
        Some(ResolvedPicture::Local(spaced))
    );

    // UNC file://server/share/...
    assert_eq!(
        resolve_picture_source(None, None, "file://fileserver/share/图%201.png?v=2#top"),
        Some(ResolvedPicture::Local(Path::new(r"\\fileserver\share\图 1.png").to_path_buf()))
    );

    // 远程 URL 与协议相对 URL
    assert_eq!(
        resolve_picture_source(None, None, "https://example.com/a.png"),
        Some(ResolvedPicture::Remote("https://example.com/a.png".to_owned()))
    );
    assert_eq!(
        resolve_picture_source(None, None, "//cdn.example.com/a.png"),
        Some(ResolvedPicture::Remote("https://cdn.example.com/a.png".to_owned()))
    );

    // data: base64 URI
    assert_eq!(
        resolve_picture_source(None, None, "data:image/png;base64,SGVsbG8="),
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
fn format_image_reference_matches_typora_resolve_image_path() {
    let doc = Path::new(r"E:\work\docs\笔记.md");
    let child = Path::new(r"E:\work\docs\note.assets\图 1 (a).png");
    let sibling = Path::new(r"E:\work\shared\cover.png");
    let other_drive = Path::new(r"D:\Images\图 2.png");

    // 1. 默认：已保存 + 优先使用相对路径 + ./ + 不转义
    let mut s = ImageSettings::default();
    let rel_child = format_image_reference(Some(doc), child, &s).unwrap();
    assert_eq!(rel_child, "./note.assets/图 1 (a).png");
    assert_eq!(format_image_markdown_destination(&rel_child), rel_child);

    // 同盘兄弟/上级目录输出 ../shared/cover.png（不加 ./）
    let rel_sibling = format_image_reference(Some(doc), sibling, &s).unwrap();
    assert_eq!(rel_sibling, "../shared/cover.png");

    // 跨盘符且开启优先使用相对路径 → 正斜杠 D:/Images/图 2.png
    let cross = format_image_reference(Some(doc), other_drive, &s).unwrap();
    assert_eq!(cross, "D:/Images/图 2.png");

    // 2. 关闭 ./ 前缀
    s.add_dot_slash = false;
    assert_eq!(
        format_image_reference(Some(doc), child, &s).unwrap(),
        "note.assets/图 1 (a).png"
    );
    assert_eq!(
        format_image_reference(Some(doc), sibling, &s).unwrap(),
        "../shared/cover.png"
    );

    // 3. 开启自动转义 URL
    s.add_dot_slash = true;
    s.auto_escape_url = true;
    assert_eq!(
        format_image_reference(Some(doc), child, &s).unwrap(),
        "./note.assets/%E5%9B%BE%201%20%28a%29.png"
    );
    assert_eq!(
        format_image_reference(Some(doc), other_drive, &s).unwrap(),
        "D:/Images/%E5%9B%BE%202.png"
    );

    // 4. 未保存文档或关闭「优先使用相对路径」：关闭转义保留 Windows `\`，开启转义转 `/` 并编码
    let unsaved_plain = ImageSettings::default();
    assert_eq!(
        format_image_reference(None, other_drive, &unsaved_plain).unwrap(),
        r"D:\Images\图 2.png"
    );
    let unsaved_escaped = ImageSettings {
        auto_escape_url: true,
        ..ImageSettings::default()
    };
    assert_eq!(
        format_image_reference(None, other_drive, &unsaved_escaped).unwrap(),
        "D:/Images/%E5%9B%BE%202.png"
    );

    let mut no_rel = ImageSettings::default();
    no_rel.prefer_relative_path = false;
    assert_eq!(
        format_image_reference(Some(doc), child, &no_rel).unwrap(),
        r"E:\work\docs\note.assets\图 1 (a).png"
    );
    no_rel.auto_escape_url = true;
    assert_eq!(
        format_image_reference(Some(doc), child, &no_rel).unwrap(),
        "E:/work/docs/note.assets/%E5%9B%BE%201%20%28a%29.png"
    );

    // 5. YAML typora-root-url：目标在 root 内输出 /...，同盘在 root 外输出 ../...，跨盘输出 D:/...
    let yaml = "typora-root-url: ..";
    let plain = ImageSettings::default();
    assert_eq!(
        format_image_reference_with_yaml(Some(doc), Some(yaml), sibling, &plain).unwrap(),
        "/shared/cover.png"
    );
    let outside_root = Path::new(r"E:\other\banner.png");
    assert_eq!(
        format_image_reference_with_yaml(Some(doc), Some(yaml), outside_root, &plain).unwrap(),
        "../other/banner.png"
    );
    assert_eq!(
        format_image_reference_with_yaml(Some(doc), Some(yaml), other_drive, &plain).unwrap(),
        "D:/Images/图 2.png"
    );
}

#[cfg(windows)]
#[test]
fn unc_images_prefer_relative_paths_within_the_same_share() {
    let doc = Path::new(r"\\fileserver\share\docs\note.md");
    let child = Path::new(r"\\fileserver\share\docs\assets\cover.png");
    let sibling = Path::new(r"\\?\UNC\FILESERVER\SHARE\assets\cover.png");
    let settings = ImageSettings::default();

    assert_eq!(
        format_image_reference(Some(doc), child, &settings).unwrap(),
        "./assets/cover.png"
    );
    assert_eq!(
        format_image_reference(Some(doc), sibling, &settings).unwrap(),
        "../assets/cover.png"
    );
}

#[cfg(windows)]
#[test]
fn absolute_unc_image_references_round_trip_as_file_uris() {
    let local_doc = Path::new(r"E:\notes\note.md");
    let other_share_doc = Path::new(r"\\localhost\other-share\note.md");
    let same_share_doc = Path::new(r"\\localhost\pumice-test-share\note.md");
    let image = Path::new(r"\\localhost\pumice-test-share\图 1#2%.png");
    let expected = "file://localhost/pumice-test-share/%E5%9B%BE%201%232%25.png";
    let mut settings = ImageSettings::default();

    // 本地文档、跨共享、未保存及 YAML 指定异盘根目录时都需要绝对引用。
    for auto_escape_url in [false, true] {
        settings.auto_escape_url = auto_escape_url;
        for doc in [Some(local_doc), Some(other_share_doc), None] {
            assert_eq!(
                format_image_reference(doc, image, &settings).unwrap(),
                expected
            );
        }
        assert_eq!(
            format_image_reference_with_yaml(
                Some(same_share_doc),
                Some("typora-root-url: 'E:/site'"),
                image,
                &settings,
            )
            .unwrap(),
            expected
        );
    }

    settings.prefer_relative_path = false;
    for unc in [
        image,
        Path::new(r"//localhost/pumice-test-share/图 1#2%.png"),
        Path::new(r"\\?\UNC\localhost\pumice-test-share\图 1#2%.png"),
    ] {
        assert_eq!(
            format_image_reference(Some(same_share_doc), unc, &settings).unwrap(),
            expected
        );
    }

    let markdown = format!("![图片]({})", format_image_markdown_destination(expected));
    let parsed = pumice_core::Markdown::parse(&markdown);
    assert_eq!(
        resolve_picture_source(Some(local_doc), None, &parsed.pictures[0].target),
        Some(ResolvedPicture::Local(image.to_path_buf()))
    );

    // 保留 localhost 盘符路径和协议相对网络图片的原有解析规则。
    assert_eq!(
        parse_file_uri_path("file://localhost/E:/notes/photo.png"),
        Some(Path::new(r"E:\notes\photo.png").to_path_buf())
    );
    assert_eq!(
        resolve_picture_source(Some(local_doc), None, "//cdn.example.com/photo.png"),
        Some(ResolvedPicture::Remote(
            "https://cdn.example.com/photo.png".into()
        ))
    );
}

#[test]
fn concurrent_picture_imports_keep_their_own_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let source_dir = temp.path().join("source");
    let target_dir = temp.path().join("assets");
    fs::create_dir(&source_dir).unwrap();
    let source = source_dir.join("photo.png");
    let copy_bytes = vec![1; 1024 * 1024];
    let download_bytes = vec![2; 1024 * 1024];
    fs::write(&source, &copy_bytes).unwrap();
    let existing_path = target_dir.join("existing.png");
    fs::create_dir(&target_dir).unwrap();
    fs::write(&existing_path, "已有图片").unwrap();
    let ready = std::sync::Barrier::new(2);
    let settings = ImageSettings::default();

    let (copied, downloaded) = std::thread::scope(|scope| {
        let copied = scope.spawn(|| {
            ready.wait();
            copy_image_typora(&source, &target_dir, None, "", &settings)
                .unwrap()
                .0
        });
        let downloaded = scope.spawn(|| {
            ready.wait();
            save_bytes_image_typora(&download_bytes, "photo.png", &target_dir, None, "", &settings)
                .unwrap()
                .0
        });
        (copied.join().unwrap(), downloaded.join().unwrap())
    });

    assert_ne!(copied, downloaded);
    assert_eq!(fs::read(copied).unwrap(), copy_bytes);
    assert_eq!(fs::read(downloaded).unwrap(), download_bytes);
    let (new_path, _) =
        save_bytes_image_typora("新图片".as_bytes(), "existing.png", &target_dir, None, "", &settings)
            .unwrap();
    assert_ne!(new_path, existing_path);
    assert_eq!(fs::read(existing_path).unwrap(), "已有图片".as_bytes());

    // 同名目录也是已占用的名称，导入仍应换名完成。
    let occupied = target_dir.join("directory.png");
    fs::create_dir(&occupied).unwrap();
    let (new_path, _) =
        save_bytes_image_typora(b"image", "directory.png", &target_dir, None, "", &settings)
            .unwrap();
    assert_ne!(new_path, occupied);
    assert!(occupied.is_dir());
}

#[test]
fn typora_naming_alt_copy_and_fixed_dir_resolution() {
    let temp = tempfile::tempdir().unwrap();
    let doc = temp.path().join("doc.md");
    let src_dir = temp.path().join("raw");
    let assets_dir = temp.path().join("assets");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&assets_dir).unwrap();

    let clip_name = clipboard_image_filename();
    assert!(clip_name.starts_with("image-") && clip_name.ends_with(".png"));
    assert_eq!(clip_name.len(), "image-20261231180000123.png".len());

    let gif_name = clipboard_image_filename_with_ext(".GIF");
    assert!(gif_name.starts_with("image-") && gif_name.ends_with(".gif"));

    assert_eq!(image_alt_from_name(Path::new("photo.png")), "photo");
    assert_eq!(image_alt_from_name(Path::new(".hidden.png")), "hidden");
    assert_eq!(image_alt_from_name(Path::new("a.v1.png")), "a.v1");
    assert_eq!(
        image_alt_from_name(Path::new("fig [1].png")),
        r"fig \[1\]"
    );

    let src = src_dir.join("dup.png");
    fs::write(&src, b"same-bytes").unwrap();
    let settings = ImageSettings::default();
    let (p1, r1) = copy_image_typora(&src, &assets_dir, Some(&doc), "", &settings).unwrap();
    let (p2, r2) = copy_image_typora(&src, &assets_dir, Some(&doc), "", &settings).unwrap();
    // 不做内容去重，第二次复制生成带 -<millis>-<seq> 后缀的独立文件。
    assert_ne!(p1, p2);
    assert_eq!(r1, "./assets/dup.png");
    assert!(r2.starts_with("./assets/dup-") && r2.ends_with(".png"));

    // 已直接位于目标目录内则跳过复制。
    let (p3, r3) = copy_image_typora(&p1, &assets_dir, Some(&doc), "", &settings).unwrap();
    assert_eq!(p3, p1);
    assert_eq!(r3, r1);

    // 未保存文档：相对目录/含 ${filename} 返回 None；固定绝对自定义目录直接返回 Some。
    let (unsaved_rel, _) = settings.resolve_insert_target_dir("", None, false);
    assert!(unsaved_rel.is_none());

    let fixed_settings = ImageSettings {
        mode: ImageMode::Custom,
        directory: assets_dir.to_string_lossy().into_owned(),
        ..ImageSettings::default()
    };
    let (unsaved_abs, _) = fixed_settings.resolve_insert_target_dir("", None, false);
    assert_eq!(unsaved_abs.unwrap().dir, assets_dir);

    let var_settings = ImageSettings {
        mode: ImageMode::Custom,
        directory: format!(r"{}\${{filename}}.assets", temp.path().display()),
        ..ImageSettings::default()
    };
    let (unsaved_var, _) = var_settings.resolve_insert_target_dir("", None, false);
    assert!(unsaved_var.is_none());
}
