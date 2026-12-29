//! `Ctrl+P` 快速打开文件浮层：融合最近 8 条文件与当前挂载目录文件，支持模糊检索与键盘跳转。

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use gpui::{prelude::*, *};
use pumice_storage::{
    FileFilter, MAX_RECENT_FILES, SidebarSettings, TreeFilterMode, is_hidden, split_name_parts,
};

use super::Workspace;
use crate::ui::{
    Backdrop, EmptyState, Field, ListRow, SmoothScrollHandle, SplitFilename, anim, icons,
    smooth_scroll_box,
    theme::{ActiveTheme, fade, metrics, mix},
};

const QUICK_OPEN_MAX_SCAN: usize = 5000;
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", ".svn", ".hg"];

/// 快速打开列表的候选文件条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickOpenCandidate {
    pub path: PathBuf,
    pub name: String,
    pub stem: String,
    pub ext: String,
    pub subtitle: String,
    pub is_recent: bool,
}

fn path_dedup_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if cfg!(windows) {
        raw.to_ascii_lowercase()
    } else {
        raw.into_owned()
    }
}

fn subtitle_for(path: &Path, root: Option<&Path>) -> String {
    if let Some(root) = root
        && let Ok(rel) = path.strip_prefix(root)
    {
        if let Some(parent) = rel.parent()
            && !parent.as_os_str().is_empty()
        {
            return parent.to_string_lossy().replace('\\', "/");
        }
        return root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".into());
    }
    path.parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

fn make_candidate(path: PathBuf, root: Option<&Path>, is_recent: bool) -> QuickOpenCandidate {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let (stem, ext) = split_name_parts(&name, false);
    let subtitle = subtitle_for(&path, root);
    QuickOpenCandidate {
        path,
        name,
        stem,
        ext,
        subtitle,
        is_recent,
    }
}

/// 合并去重最近文件（最多 8 条）与当前目录扫描结果。
pub fn merge_quick_open_candidates(
    recent: &[PathBuf],
    folder_files: &[PathBuf],
    root: Option<&Path>,
) -> Vec<QuickOpenCandidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(recent.len().min(MAX_RECENT_FILES) + folder_files.len());

    for path in recent.iter().take(MAX_RECENT_FILES) {
        if seen.insert(path_dedup_key(path)) {
            out.push(make_candidate(path.clone(), root, true));
        }
    }
    for path in folder_files {
        if seen.insert(path_dedup_key(path)) {
            out.push(make_candidate(path.clone(), root, false));
        }
    }
    out
}

/// 简单高效的模糊打分：支持大小写不敏感的前缀、子串及有序子序列匹配。
fn fuzzy_score(candidate: &QuickOpenCandidate, query: &str) -> Option<u32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(100);
    }
    let name_lower = candidate.name.to_lowercase();
    if name_lower == q {
        return Some(1000);
    }
    if name_lower.starts_with(&q) {
        return Some(850);
    }
    if let Some(pos) = name_lower.find(&q) {
        return Some(700u32.saturating_sub((pos as u32).min(200)));
    }
    let combined = format!("{}/{}", candidate.subtitle.to_lowercase(), name_lower);
    if let Some(pos) = combined.find(&q) {
        return Some(480u32.saturating_sub((pos as u32).min(200)));
    }
    if is_subsequence(&q, &name_lower) {
        return Some(320);
    }
    if is_subsequence(&q, &combined) {
        return Some(180);
    }
    None
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut target) = chars.next() else {
        return true;
    };
    for ch in haystack.chars() {
        if ch == target {
            match chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

/// 按输入关键词过滤并按相关度与最近记录优先级排序。
pub fn filter_quick_open<'a>(
    candidates: &'a [QuickOpenCandidate],
    query: &str,
) -> Vec<&'a QuickOpenCandidate> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return candidates.iter().collect();
    }
    let mut scored: Vec<(u32, bool, usize, &'a QuickOpenCandidate)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            fuzzy_score(item, trimmed).map(|score| (score, item.is_recent, idx, item))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored.into_iter().map(|(_, _, _, item)| item).collect()
}

fn scan_quick_open_folder(root: &Path, filter: &FileFilter) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if files.len() >= QUICK_OPEN_MAX_SCAN {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let hidden = is_hidden(&path, Some(&meta));
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| name.to_owned());
            if meta.is_dir() {
                if SKIP_DIRS.iter().any(|skip| name.eq_ignore_ascii_case(skip)) {
                    continue;
                }
                if filter.allows_dir(&rel, name, hidden) {
                    subdirs.push(path);
                }
            } else if meta.is_file() && filter.allows_file(&rel, name, &path, hidden) {
                files.push(path);
                if files.len() >= QUICK_OPEN_MAX_SCAN {
                    break;
                }
            }
        }
        subdirs.sort();
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    files
}

pub struct QuickOpenState {
    pub open: bool,
    pub cursor: usize,
    pub gen_id: usize,
    pub field: Entity<Field>,
    last_field_version: u64,
    pub scroll: SmoothScrollHandle,
    candidates: Vec<QuickOpenCandidate>,
    loading: bool,
    scan_seq: u64,
    _scan_task: Option<Task<()>>,
    _sub: Subscription,
}

impl QuickOpenState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let field = cx.new(|cx| {
            Field::new("", cx)
                .placeholder("输入文件名或路径快速打开…")
                .plain()
                .large()
        });
        let initial_version = field.read(cx).content_version();
        let sub = cx.observe(&field, |this, field, cx| {
            let ver = field.read(cx).content_version();
            if this.quick_open.last_field_version != ver {
                this.quick_open.last_field_version = ver;
                this.quick_open.cursor = 0;
                cx.notify();
            }
        });
        Self {
            open: false,
            cursor: 0,
            gen_id: 0,
            field,
            last_field_version: initial_version,
            scroll: SmoothScrollHandle::new(),
            candidates: Vec::new(),
            loading: false,
            scan_seq: 0,
            _scan_task: None,
            _sub: sub,
        }
    }

    pub fn open(
        &mut self,
        recent: Vec<PathBuf>,
        root: Option<PathBuf>,
        sidebar_settings: SidebarSettings,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.gen_id += 1;
        self.open = true;
        self.cursor = 0;
        self.scroll.reset();
        self.field.update(cx, |f, cx| f.set("", cx));
        self.last_field_version = self.field.read(cx).content_version();
        self.field.read(cx).focus().focus(window);

        self.candidates = merge_quick_open_candidates(&recent, &[], root.as_deref());
        self.scan_seq += 1;
        let seq = self.scan_seq;
        self._scan_task = None;

        if let Some(root_dir) = root {
            self.loading = true;
            let filter = FileFilter::compile_tree(&sidebar_settings).unwrap_or_else(|_| {
                let mut fallback = sidebar_settings;
                fallback.tree_filter_mode = TreeFilterMode::Supported;
                FileFilter::compile_tree(&fallback).unwrap()
            });
            self._scan_task = Some(cx.spawn(async move |weak, cx| {
                let scan_root = root_dir.clone();
                let scanned = cx
                    .background_executor()
                    .spawn(async move { scan_quick_open_folder(&scan_root, &filter) })
                    .await;
                _ = weak.update(cx, |this, cx| {
                    if this.quick_open.scan_seq != seq || !this.quick_open.open {
                        return;
                    }
                    this.quick_open.loading = false;
                    this.quick_open.candidates = merge_quick_open_candidates(
                        &this.session.settings.recent,
                        &scanned,
                        Some(&root_dir),
                    );
                    cx.notify();
                });
            }));
        } else {
            self.loading = false;
        }
    }

    pub fn close(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.loading = false;
        self.scan_seq += 1;
        self._scan_task = None;
        self.scroll.reset();
        self.field.update(cx, |f, cx| f.set("", cx));
        true
    }

    pub fn filtered(&self, cx: &App) -> Vec<&QuickOpenCandidate> {
        let query = self.field.read(cx).text();
        filter_quick_open(&self.candidates, &query)
    }

    pub fn move_cursor(&mut self, delta: isize, cx: &App) -> bool {
        let count = self.filtered(cx).len();
        if count == 0 {
            return false;
        }
        let cursor = self.cursor.min(count - 1) as isize + delta;
        self.cursor = cursor.clamp(0, count as isize - 1) as usize;
        true
    }

    pub fn selected_path(&self, cx: &App) -> Option<PathBuf> {
        let items = self.filtered(cx);
        let idx = self.cursor.min(items.len().saturating_sub(1));
        items.get(idx).map(|item| item.path.clone())
    }

    pub fn render(&self, entity: &Entity<Workspace>, cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let card_bg = if theme.dark {
            theme.surfaces.panel_bg
        } else {
            theme.surfaces.window_bg
        };
        let items = self.filtered(cx);
        let active_cursor = self.cursor.min(items.len().saturating_sub(1));
        let owner_dismiss = entity.clone();
        let owner_keys = entity.clone();

        // 8 条完整条目：8*44 + 7*2 + 上下 8*2 = 382px，避免最近列表底部出现半行截断。
        let mut list = div()
            .id("quick-open-list")
            .max_h(px(382.))
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(2.));

        if items.is_empty() {
            let empty_msg = if self.loading {
                "正在扫描当前目录…"
            } else {
                "没有匹配的文件"
            };
            list = list.child(EmptyState::new(empty_msg).padding(16., 28.));
        } else {
            for (idx, item) in items.into_iter().enumerate() {
                let selected = idx == active_cursor;
                let open_path = item.path.clone();
                let owner_exec = entity.clone();
                let filename = SplitFilename::new(item.stem.clone(), item.ext.clone())
                    .font_size(13.)
                    .lit(if selected { 1. } else { 0. }, selected, &theme);
                let filename = if selected {
                    filename.font_weight(FontWeight::MEDIUM)
                } else {
                    filename
                };
                let (badge_bg, badge_fg) = if selected {
                    (
                        fade(theme.accent.primary, if theme.dark { 0.22 } else { 0.12 }),
                        theme.accent.primary,
                    )
                } else {
                    (
                        fade(
                            mix(card_bg, theme.text.primary, if theme.dark { 0.09 } else { 0.06 }),
                            1.0,
                        ),
                        theme.text.muted,
                    )
                };
                list = list.child(
                    ListRow::new(("quick-open-item", idx))
                        .height(44.)
                        .padding(10., 0.)
                        .gap(10.)
                        .radius(8.)
                        .active(selected)
                        .on_click(move |_, window, cx| {
                            let path = open_path.clone();
                            owner_exec.update(cx, |this, cx| {
                                this.open_from_quick_open(path, window, cx);
                            });
                        })
                        .child(
                            div()
                                .w(px(18.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icons::icon(
                                    icons::FILE,
                                    14.,
                                    if selected {
                                        theme.accent.primary
                                    } else {
                                        theme.text.muted
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().line_height(px(18.)).child(filename))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .line_height(px(15.))
                                        .text_color(theme.text.muted)
                                        .truncate()
                                        .child(item.subtitle.clone()),
                                ),
                        )
                        .when(item.is_recent, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(badge_bg)
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(badge_fg)
                                    .child("最近"),
                            )
                        }),
                );
            }
        }

        let card = div()
            .id("quick-open-card")
            .w(px(540.))
            .max_w(px(540.))
            .rounded(px(14.))
            .bg(card_bg)
            .shadow(theme.shadow_modal())
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "up" => {
                        owner_keys.update(cx, |this, cx| {
                            if this.quick_open.move_cursor(-1, cx) {
                                cx.notify();
                            }
                        });
                        cx.stop_propagation();
                    }
                    "down" => {
                        owner_keys.update(cx, |this, cx| {
                            if this.quick_open.move_cursor(1, cx) {
                                cx.notify();
                            }
                        });
                        cx.stop_propagation();
                    }
                    "enter" => {
                        owner_keys.update(cx, |this, cx| {
                            if let Some(path) = this.quick_open.selected_path(cx) {
                                this.open_from_quick_open(path, window, cx);
                            }
                        });
                        cx.stop_propagation();
                    }
                    "escape" => {
                        owner_keys.update(cx, |this, cx| this.close_quick_open(window, cx));
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(
                div()
                    .px(px(16.))
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icons::icon(icons::SEARCH, 15., theme.text.muted))
                    .child(div().flex_1().min_w_0().child(self.field.clone())),
            )
            .child(
                div()
                    .mx(px(14.))
                    .h(px(1.))
                    .bg(fade(theme.borders.subtle, 0.55)),
            )
            .child(smooth_scroll_box(list, &self.scroll));

        let wrapped = anim::fade_slide_in(
            card,
            ("quick-open-anim", self.gen_id),
            -10.,
            anim::OVERLAY,
        );

        Some(
            Backdrop::scrim("quick-open-backdrop", move |window, cx| {
                owner_dismiss.update(cx, |this, cx| this.close_quick_open(window, cx));
            })
            .child(
                div()
                    .size_full()
                    .pt(px(metrics::TITLEBAR_H + 54.))
                    .flex()
                    .justify_center()
                    .items_start()
                    .child(wrapped),
            )
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pumice_storage::MAX_RECENT_FILES;

    use super::{filter_quick_open, merge_quick_open_candidates};

    #[test]
    fn merge_deduplicates_recent_and_folder_and_caps_recent_at_eight() {
        let root = PathBuf::from(r"C:\notes");
        let recent: Vec<PathBuf> = (0..10)
            .map(|i| root.join(format!("r{i}.md")))
            .collect();
        let folder = vec![
            root.join("r0.md"),
            root.join("sub").join("guide.md"),
            root.join("alpha.markdown"),
        ];
        let merged = merge_quick_open_candidates(&recent, &folder, Some(&root));
        assert_eq!(merged.len(), 10); // 8 recent + 2 unique folder files
        assert_eq!(merged.iter().filter(|c| c.is_recent).count(), MAX_RECENT_FILES);
        assert_eq!(merged[0].name, "r0.md");
        assert_eq!(merged[8].subtitle, "sub");
    }

    #[test]
    fn filter_supports_prefix_substring_and_subsequence_ranking() {
        let root = PathBuf::from(r"C:\notes");
        let candidates = merge_quick_open_candidates(
            &[root.join("design_spec.md")],
            &[
                root.join("docs").join("architecture.md"),
                root.join("ds_notes.md"),
                root.join("misc.md"),
            ],
            Some(&root),
        );

        let all = filter_quick_open(&candidates, "");
        assert_eq!(all.len(), 4);

        let subseq = filter_quick_open(&candidates, "dsn");
        assert_eq!(subseq.len(), 2);
        assert_eq!(subseq[0].name, "design_spec.md");
        assert_eq!(subseq[1].name, "ds_notes.md");

        let by_dir = filter_quick_open(&candidates, "docs/arch");
        assert_eq!(by_dir.len(), 1);
        assert_eq!(by_dir[0].name, "architecture.md");
    }
}
