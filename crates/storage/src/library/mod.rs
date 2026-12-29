//! 文件库与目录管理模块：过滤、排序、扫描、摘要、CRUD、跨文件搜索与目录监听。

pub mod filter;
pub mod fs_ops;
pub mod scan;
pub mod search;
pub mod sort;
pub mod summary;
pub mod types;
pub mod watcher;

pub use filter::*;
pub use fs_ops::*;
pub use scan::*;
pub use search::*;
pub use sort::*;
pub use summary::*;
pub use types::*;
pub use watcher::*;

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
    };

    use super::*;
    use crate::settings::{SidebarSettings, SortBy, SortOrder, TreeFilterMode};

    #[test]
    fn filter_supports_supported_custom_exclude_and_all_modes() {
        let mut settings = SidebarSettings::default();
        let supported = FileFilter::compile_tree(&settings).unwrap();
        assert!(supported.allows_file("note.md", "note.md", Path::new("note.md"), false));
        assert!(supported.allows_file("sub/a.txt", "a.txt", Path::new("sub/a.txt"), false));
        assert!(!supported.allows_file("data.csv", "data.csv", Path::new("data.csv"), false));
        assert!(!supported.allows_file(".secret.md", ".secret.md", Path::new(".secret.md"), true));

        settings.tree_filter_mode = TreeFilterMode::Custom;
        settings.tree_filter_patterns = vec!["*.csv".into(), "!**/draft-*.md".into()];
        let custom = FileFilter::compile_tree(&settings).unwrap();
        assert!(custom.allows_file("note.md", "note.md", Path::new("note.md"), false));
        assert!(custom.allows_file("sub/data.csv", "data.csv", Path::new("sub/data.csv"), false));
        assert!(!custom.allows_file("draft-1.md", "draft-1.md", Path::new("draft-1.md"), false));
        assert!(!custom.allows_file(
            "sub/draft-2.md",
            "draft-2.md",
            Path::new("sub/draft-2.md"),
            false
        ));

        settings.tree_filter_mode = TreeFilterMode::All;
        settings.show_hidden_files = true;
        let all = FileFilter::compile_tree(&settings).unwrap();
        assert!(all.allows_file("pic.png", "pic.png", Path::new("pic.png"), false));
        assert!(all.allows_file(".env", ".env", Path::new(".env"), true));
    }

    #[test]
    fn glob_validation_rejects_empty_exclusion_and_bad_syntax() {
        assert!(validate_glob_patterns(&["*.csv".into(), "!**/draft-*.md".into()]).is_ok());
        assert!(validate_glob_patterns(&["!".into()]).is_err());
        assert!(validate_glob_patterns(&["[unclosed".into()]).is_err());
    }

    #[test]
    fn natural_cmp_orders_numbers_numerically_and_case_insensitively() {
        let mut names = vec!["第10章.md", "第2章.md", "第1章.md", "b.md", "A.md"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["A.md", "b.md", "第1章.md", "第2章.md", "第10章.md"]);
    }

    #[test]
    fn sort_entries_respects_group_by_folder_and_order() {
        let mk = |name: &str, rel_dir: &str, is_dir: bool| FileEntry {
            path: PathBuf::from(rel_dir).join(name),
            rel_dir: rel_dir.to_owned(),
            name: name.to_owned(),
            stem: name.to_owned(),
            ext: String::new(),
            is_dir,
            editable: !is_dir,
            modified: None,
            created: None,
        };
        let mut list = vec![
            mk("a.md", "", false),
            mk("dir_b", "", true),
            mk("dir_a", "", true),
        ];
        sort_entries(&mut list, SortBy::Natural, SortOrder::Desc, true);
        assert_eq!(
            list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["dir_b", "dir_a", "a.md"]
        );

        sort_entries(&mut list, SortBy::Natural, SortOrder::Asc, false);
        assert_eq!(
            list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["a.md", "dir_a", "dir_b"]
        );
    }

    #[test]
    fn editable_text_distinguishes_utf8_and_binary() {
        let temp = tempfile::tempdir().unwrap();
        let json_path = temp.path().join("config.json");
        fs::write(&json_path, "{\"key\":\"中文\"}").unwrap();
        assert!(is_editable_text(&json_path));

        let png_path = temp.path().join("img.png");
        fs::write(&png_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        assert!(!is_editable_text(&png_path));
    }

    #[test]
    fn summary_strips_front_matter_title_and_markdown_noise() {
        let raw = "\u{feff}---\ntitle: Demo\ntags: [a, b]\n---\n\n# 笔记标题\n\n> 第一行 **加粗** 与 `代码` 和 [链接](https://a.com)\n![图片](img.png)\n- [x] 第二行任务\n";
        let summary = extract_summary_from_text(raw, "笔记标题");
        assert_eq!(summary, "第一行 加粗 与 代码 和 链接 第二行任务");
    }

    #[test]
    fn library_scan_triggers_oversize_guard_and_skips_node_modules() {
        let temp = tempfile::tempdir().unwrap();
        let nm = temp.path().join("node_modules");
        fs::create_dir(&nm).unwrap();
        fs::write(nm.join("ignored.md"), "skip").unwrap();
        for i in 0..6 {
            fs::write(
                temp.path().join(format!("note-{i}.md")),
                format!("# note-{i}\nhello {i}"),
            )
            .unwrap();
        }
        let filter = FileFilter::compile_library(&SidebarSettings::default()).unwrap();
        let ok = scan_library(
            temp.path(),
            &filter,
            SortBy::Natural,
            SortOrder::Asc,
            true,
            10,
        )
        .unwrap();
        match ok {
            LibraryScanResult::Items(items) => assert_eq!(items.len(), 6),
            LibraryScanResult::Oversize { .. } => panic!("不应超限"),
        }
        let over = scan_library(
            temp.path(),
            &filter,
            SortBy::Natural,
            SortOrder::Asc,
            true,
            5,
        )
        .unwrap();
        assert_eq!(over, LibraryScanResult::Oversize { limit: 5 });
    }

    #[test]
    fn file_crud_and_move_conflicts_work_safely() {
        let temp = tempfile::tempdir().unwrap();
        let created = create_file(temp.path(), "笔记").unwrap();
        assert_eq!(created.file_name().unwrap(), "笔记.md");
        fs::write(&created, "content").unwrap();

        let renamed = rename_entry(&created, "NOTE.md").unwrap();
        let case_renamed = rename_entry(&renamed, "note.md").unwrap();
        assert_eq!(case_renamed.file_name().unwrap(), "note.md");

        let copy = duplicate_file(&case_renamed).unwrap();
        assert_eq!(copy.file_name().unwrap(), "note (copy).md");

        let sub = create_folder(temp.path(), "sub").unwrap();
        assert!(move_entry(&sub, &sub, MoveConflict::Abort).is_err());

        fs::write(sub.join("note.md"), "existing").unwrap();
        assert!(
            move_entry(&case_renamed, &sub, MoveConflict::Abort)
                .unwrap()
                .is_none()
        );
        let kept = move_entry(&case_renamed, &sub, MoveConflict::KeepBoth)
            .unwrap()
            .unwrap();
        assert_eq!(kept.file_name().unwrap(), "note (copy).md");

        let replaced = move_entry(&copy, &sub, MoveConflict::Replace)
            .unwrap()
            .unwrap();
        assert_eq!(replaced.file_name().unwrap(), "note (copy).md");
        let _ = fs::read_to_string(&replaced).unwrap();
    }

    #[test]
    fn search_folder_supports_case_whole_word_regex_and_cancel() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("a.md"),
            "\u{feff}Alpha alpha\nalphabet 123\n",
        )
        .unwrap();
        fs::write(temp.path().join("b.md"), "Alpha-99\n").unwrap();
        let filter = FileFilter::compile_tree(&SidebarSettings::default()).unwrap();
        let cancel = AtomicBool::new(false);

        let exact = search_folder(
            temp.path(),
            "Alpha",
            &SearchOptions {
                case_sensitive: true,
                whole_word: true,
                use_regex: false,
            },
            &filter,
            &cancel,
        )
        .unwrap();
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].hits.len(), 1);
        assert_eq!(exact[0].hits[0].byte_offset, 0);
        assert_eq!(exact[1].hits.len(), 1);

        let regex_hits = search_folder(
            temp.path(),
            r"Alpha-\d+",
            &SearchOptions {
                case_sensitive: true,
                whole_word: false,
                use_regex: true,
            },
            &filter,
            &cancel,
        )
        .unwrap();
        assert_eq!(regex_hits.len(), 1);
        assert_eq!(regex_hits[0].name, "b.md");

        cancel.store(true, AtomicOrdering::Relaxed);
        let cancelled = search_folder(
            temp.path(),
            "Alpha",
            &SearchOptions::default(),
            &filter,
            &cancel,
        )
        .unwrap();
        assert!(cancelled.is_empty());
    }

    #[test]
    fn editable_text_probes_only_first_8k_and_handles_split_utf8() {
        let temp = tempfile::tempdir().unwrap();
        // 构造恰好在第 8192 字节切分 3 字节中文字符的合法 UTF-8 文件。
        let mut split_utf8 = vec![b'a'; 8191];
        split_utf8.extend_from_slice("中".as_bytes());
        split_utf8.extend_from_slice(b"tail");
        let split_path = temp.path().join("split.log");
        fs::write(&split_path, &split_utf8).unwrap();
        assert!(is_editable_text(&split_path));

        // 头部存在 NUL 字节应判定为不可编辑。
        let bin_path = temp.path().join("bin.dat");
        fs::write(&bin_path, b"hello\0world").unwrap();
        assert!(!is_editable_text(&bin_path));

        // 小于 8 KiB 但末尾存在不完整 UTF-8 序列应判定为不可编辑。
        let bad_tail = temp.path().join("bad.dat");
        fs::write(&bad_tail, &[b'a', 0xe4, 0xb8]).unwrap();
        assert!(!is_editable_text(&bad_tail));
    }

    #[test]
    fn clip_search_line_uses_local_window_on_huge_minified_line() {
        let mut huge = "a".repeat(200_000);
        let target_start = huge.len();
        huge.push_str("NEEDLE中文");
        let target_end = huge.len();
        huge.push_str(&"b".repeat(200_000));

        let (clipped, hl) = search::clip_search_line(&huge, target_start..target_end);
        assert!(clipped.starts_with('…'));
        assert!(clipped.ends_with('…'));
        assert_eq!(&clipped[hl], "NEEDLE中文");
        assert!(clipped.chars().count() <= 122);
    }

    #[test]
    fn watcher_uses_mounted_root_and_keeps_refreshes_for_visible_folders() {
        use notify::{Event, EventKind, event::AccessKind};

        let root = std::path::absolute("target/mounted").unwrap();
        for path in [
            "docs/notes.md",
            "target/notes.md",
            "node_modules/notes.md",
            ".git/notes.md",
        ] {
            let event = Event::new(EventKind::Any).add_path(root.join(path));
            assert!(watcher::should_refresh(&root, &event));
        }
        let outside = root.with_file_name("other").join("notes.md");
        let event = Event::new(EventKind::Any).add_path(outside.clone());
        assert!(!watcher::should_refresh(&root, &event));
        let escape = Event::new(EventKind::Any).add_path(root.join("../notes.md"));
        assert!(!watcher::should_refresh(&root, &escape));
        let rename = event.add_path(root.join("notes.md"));
        assert!(watcher::should_refresh(&root, &rename));
        let access = Event::new(EventKind::Access(AccessKind::Any)).add_path(root.join("notes.md"));
        assert!(!watcher::should_refresh(&root, &access));
        assert!(watcher::should_refresh(
            &root,
            &Event::new(EventKind::Other)
        ));
    }
}
