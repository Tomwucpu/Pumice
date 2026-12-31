//! 编辑区右键上下文菜单（完整复刻 Typora 1.14.9：横排紧凑图标按钮行 + 6 个悬停/键盘二级子菜单 + 视口防裁切）。

use std::{cell::Cell, ops::Range, path::PathBuf, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Entity, FocusHandle, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Point, SharedString, Size,
    StatefulInteractiveElement, Styled, Window, canvas, div, point, prelude::FluentBuilder as _,
    px,
};
use pumice_core::FormatCmd;
use pumice_storage::{ResolvedShortcuts, ShortcutCommandId, is_path_in_dir};

use super::Workspace;
use crate::{
    features::{
        editor::{
            ContextRawBlockKind, EditorContextSnapshot, SaveMediaKind, TableContextAction,
            ToolbarListKind,
        },
        table::TableCopyMode,
    },
    ui::{
        ActiveShortcuts, MenuItem, MenuSurface, SUBMENU_GAP, attach_anchored_tooltip,
        dismiss_tooltip, elevate_layer, icons,
        theme::{ActiveTheme, fade},
    },
};

const MAIN_MENU_W: f32 = 224.0;
const SUBMENU_DEFAULT_W: f32 = 216.0;
const SUBMENU_SWITCH_SYNTAX_W: f32 = 252.0;
const SUBMENU_ZOOM_W: f32 = 128.0;
const ROW_ITEM_H: f32 = 28.0;
const ROW_STRIP_H: f32 = 30.0;
const ROW_DIVIDER_H: f32 = 9.0;
const MENU_PAD: f32 = 5.0;
const VIEWPORT_MARGIN: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubmenuId {
    CopyPasteAs,
    Table,
    BlockStyle,
    Insert,
    ZoomImage,
    SwitchImageSyntax,
}

/// 编辑区右键菜单全部可执行动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    // 剪贴板与基础编辑
    Cut,
    Copy,
    Paste,
    PastePlain,
    DeleteSelection,
    // 复制为
    CopyAsMarkdown,
    CopyAsHtml,
    CopyWithoutThemeStyling,
    CopyAsPlain,
    // 专项复制
    CopyLinkAddress(String),
    CopyEmoji(String),
    CopyImageBitmap,
    CopyCodeBlockContent(Range<usize>),
    AutoIndentCodeBlock {
        block_start: usize,
        selected_only: bool,
    },
    // 公式与图表专项导出
    CopyMathAsImage,
    CopyMathToMsWord,
    CopyMathAsMathMl,
    CopyMathAsTex(String),
    CopyDiagramAsImage,
    CopyDiagramAsHtml,
    // 媒体另存为
    SaveMediaAs(SaveMediaKind),
    // 图片文件操作
    RevealLocalImage(PathBuf),
    OpenRemoteImageInBrowser(String),
    CopyImageToConfiguredDir(PathBuf),
    CopyImageToPickedDir,
    MoveImageToConfiguredDir(PathBuf),
    RenameOrMoveImage,
    ZoomImage {
        range: Range<usize>,
        percent: u16,
    },
    SwitchImageSyntax {
        range: Range<usize>,
        to_html: bool,
    },
    DeleteLocalImageFile {
        range: Range<usize>,
        path: PathBuf,
    },
    DeleteImageSyntax(Range<usize>),
    // 超链接与原始块
    OpenLink(String),
    EditRawBlock(ContextRawBlockKind),
    // 格式与插入
    Format(FormatCmd),
    InsertImageDialog,
    InsertTableModal,
    InsertFrontMatter,
    DeleteBlock(Range<usize>),
    // 表格操作
    Table {
        range: Range<usize>,
        cell: (usize, usize),
        action: TableContextAction,
    },
}

#[derive(Clone, Debug)]
pub struct CompactBtn {
    pub id: &'static str,
    pub icon: &'static str,
    pub tooltip: String,
    pub shortcut: Option<String>,
    pub active: bool,
    pub disabled: bool,
    pub danger: bool,
    pub action: ContextMenuAction,
}

#[derive(Clone, Debug)]
pub struct ActionRow {
    pub id: &'static str,
    pub label: String,
    pub shortcut: Option<String>,
    pub checked: Option<bool>,
    pub disabled: bool,
    pub danger: bool,
    pub action: ContextMenuAction,
}

#[derive(Clone, Debug)]
pub enum SubmenuEntry {
    Item(ActionRow),
    Divider,
}

#[derive(Clone, Debug)]
pub struct SubmenuRow {
    pub id: SubmenuId,
    pub label: String,
    pub width: f32,
    pub entries: Vec<SubmenuEntry>,
}

#[derive(Clone, Debug)]
pub enum ContextMenuRow {
    CompactStrip(Vec<CompactBtn>),
    Item(ActionRow),
    Submenu(SubmenuRow),
    Divider,
}

#[derive(Clone, Debug, Default)]
pub struct ContextMenuModel {
    pub rows: Vec<ContextMenuRow>,
}

impl ContextMenuModel {
    /// 根据编辑器上下文快照与当前生效快捷键纯函数构建完整右键菜单模型。
    pub fn build(snap: &EditorContextSnapshot, shortcuts: &ResolvedShortcuts) -> Self {
        let sc = |id: ShortcutCommandId| shortcuts.primary_display(id);
        let ro = snap.readonly;

        // ── 1. 源代码模式（严格对齐 Typora #context-menu-for-source：剪切 / 复制 / 粘贴）──
        if snap.source_mode {
            let can_copy = snap.has_selection || snap.line_wise_copy_cut;
            let mut rows = Vec::new();
            if !ro {
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "src-cut",
                    label: "剪切".into(),
                    shortcut: sc(ShortcutCommandId::EditCut),
                    checked: None,
                    disabled: !can_copy,
                    danger: false,
                    action: ContextMenuAction::Cut,
                }));
            }
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "src-copy",
                label: "复制".into(),
                shortcut: sc(ShortcutCommandId::EditCopy),
                checked: None,
                disabled: !can_copy,
                danger: false,
                action: ContextMenuAction::Copy,
            }));
            if !ro {
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "src-paste",
                    label: "粘贴".into(),
                    shortcut: sc(ShortcutCommandId::EditPaste),
                    checked: None,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Paste,
                }));
            }
            return Self { rows };
        }

        // ── 2. 实时模式主菜单（按 Typora 1.14.9 自上而下分段顺序）──
        let mut rows: Vec<ContextMenuRow> = Vec::new();

        // 2.1 图片操作分段（本地 / 远程 / 其他）
        if let Some(img) = &snap.image {
            if let Some(local_path) = img.local_path() {
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "img-reveal",
                    label: "打开图片位置…".into(),
                    shortcut: None,
                    checked: None,
                    disabled: !img.local_exists,
                    danger: false,
                    action: ContextMenuAction::RevealLocalImage(local_path.clone()),
                }));
                if !ro {
                    if let Some((ref target_dir, ref label)) = snap.configured_image_dir
                        && !is_path_in_dir(local_path, target_dir)
                    {
                        rows.push(ContextMenuRow::Item(ActionRow {
                            id: "img-copy-cfg",
                            label: format!("复制到 {label}"),
                            shortcut: None,
                            checked: None,
                            disabled: !img.local_exists,
                            danger: false,
                            action: ContextMenuAction::CopyImageToConfiguredDir(target_dir.clone()),
                        }));
                    }
                    rows.push(ContextMenuRow::Item(ActionRow {
                        id: "img-copy-to",
                        label: "复制图片到…".into(),
                        shortcut: None,
                        checked: None,
                        disabled: !img.local_exists,
                        danger: false,
                        action: ContextMenuAction::CopyImageToPickedDir,
                    }));
                    if snap.doc_saved
                        && let Some((ref target_dir, ref label)) = snap.configured_image_dir
                        && !is_path_in_dir(local_path, target_dir)
                    {
                        rows.push(ContextMenuRow::Item(ActionRow {
                            id: "img-move-cfg",
                            label: format!("移动到 {label}"),
                            shortcut: None,
                            checked: None,
                            disabled: !img.local_exists,
                            danger: false,
                            action: ContextMenuAction::MoveImageToConfiguredDir(target_dir.clone()),
                        }));
                    }
                    rows.push(ContextMenuRow::Item(ActionRow {
                        id: "img-rename-move",
                        label: "重命名 / 移动图片到…".into(),
                        shortcut: None,
                        checked: None,
                        disabled: !img.local_exists,
                        danger: false,
                        action: ContextMenuAction::RenameOrMoveImage,
                    }));
                    rows.push(build_zoom_image_submenu(img));
                    rows.push(build_switch_image_syntax_submenu(img));
                    rows.push(ContextMenuRow::Item(ActionRow {
                        id: "img-delete-local",
                        label: "删除图片文件".into(),
                        shortcut: None,
                        checked: None,
                        disabled: !img.local_exists,
                        danger: true,
                        action: ContextMenuAction::DeleteLocalImageFile {
                            range: img.range.clone(),
                            path: local_path.clone(),
                        },
                    }));
                }
                rows.push(ContextMenuRow::Divider);
            } else if let Some(remote_url) = img.remote_url() {
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "img-open-browser",
                    label: "在浏览器中打开图片…".into(),
                    shortcut: None,
                    checked: None,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::OpenRemoteImageInBrowser(remote_url.to_owned()),
                }));
                if !ro {
                    if let Some((ref target_dir, ref label)) = snap.configured_image_dir {
                        rows.push(ContextMenuRow::Item(ActionRow {
                            id: "img-remote-copy-cfg",
                            label: format!("复制到 {label}"),
                            shortcut: None,
                            checked: None,
                            disabled: false,
                            danger: false,
                            action: ContextMenuAction::CopyImageToConfiguredDir(target_dir.clone()),
                        }));
                    }
                    rows.push(ContextMenuRow::Item(ActionRow {
                        id: "img-remote-copy-to",
                        label: "复制图片到…".into(),
                        shortcut: None,
                        checked: None,
                        disabled: false,
                        danger: false,
                        action: ContextMenuAction::CopyImageToPickedDir,
                    }));
                    rows.push(build_zoom_image_submenu(img));
                    rows.push(build_switch_image_syntax_submenu(img));
                    rows.push(ContextMenuRow::Item(ActionRow {
                        id: "img-delete-remote",
                        label: "删除图片".into(),
                        shortcut: None,
                        checked: None,
                        disabled: false,
                        danger: true,
                        action: ContextMenuAction::DeleteImageSyntax(img.range.clone()),
                    }));
                }
                rows.push(ContextMenuRow::Divider);
            } else if !ro {
                rows.push(build_zoom_image_submenu(img));
                rows.push(build_switch_image_syntax_submenu(img));
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "img-delete-other",
                    label: "删除图片".into(),
                    shortcut: None,
                    checked: None,
                    disabled: false,
                    danger: true,
                    action: ContextMenuAction::DeleteImageSyntax(img.range.clone()),
                }));
                rows.push(ContextMenuRow::Divider);
            }
        }

        // 2.2 超链接跳转
        if let Some(link) = &snap.link {
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "link-open",
                label: "打开链接".into(),
                shortcut: Some("Ctrl+Click".into()),
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::OpenLink(link.target.clone()),
            }));
            rows.push(ContextMenuRow::Divider);
        }

        // 2.3 未展开预览态原始块「编辑」
        if !ro
            && let Some(raw) = snap.raw_block_preview
        {
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "raw-edit",
                label: "编辑".into(),
                shortcut: Some("Click".into()),
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::EditRawBlock(raw),
            }));
            rows.push(ContextMenuRow::Divider);
        }

        // 2.4 剪贴板紧凑图标行 / 原始块复制
        let is_raw_non_html = matches!(
            snap.raw_block_preview,
            Some(ContextRawBlockKind::Math(_) | ContextRawBlockKind::Diagram(_))
        );
        let is_raw_html = matches!(snap.raw_block_preview, Some(ContextRawBlockKind::Html(_)));
        let can_copy_text = snap.has_selection || snap.line_wise_copy_cut;

        if is_raw_non_html {
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "raw-copy",
                label: "复制".into(),
                shortcut: sc(ShortcutCommandId::EditCopy),
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::Copy,
            }));
        } else if !is_raw_html {
            if ro {
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "ro-copy",
                    label: "复制".into(),
                    shortcut: sc(ShortcutCommandId::EditCopy),
                    checked: None,
                    disabled: !can_copy_text,
                    danger: false,
                    action: ContextMenuAction::Copy,
                }));
            } else {
                rows.push(ContextMenuRow::CompactStrip(vec![
                    CompactBtn {
                        id: "strip-cut",
                        icon: icons::CUT,
                        tooltip: "剪切".into(),
                        shortcut: sc(ShortcutCommandId::EditCut),
                        active: false,
                        disabled: !can_copy_text,
                        danger: false,
                        action: ContextMenuAction::Cut,
                    },
                    CompactBtn {
                        id: "strip-copy",
                        icon: icons::COPY,
                        tooltip: "复制".into(),
                        shortcut: sc(ShortcutCommandId::EditCopy),
                        active: false,
                        disabled: !can_copy_text,
                        danger: false,
                        action: ContextMenuAction::Copy,
                    },
                    CompactBtn {
                        id: "strip-paste",
                        icon: icons::PASTE,
                        tooltip: "粘贴".into(),
                        shortcut: sc(ShortcutCommandId::EditPaste),
                        active: false,
                        disabled: false,
                        danger: false,
                        action: ContextMenuAction::Paste,
                    },
                    CompactBtn {
                        id: "strip-delete",
                        icon: icons::TRASH,
                        tooltip: "删除所选范围".into(),
                        shortcut: Some("Del".into()),
                        active: false,
                        disabled: !snap.has_selection,
                        danger: false,
                        action: ContextMenuAction::DeleteSelection,
                    },
                ]));
            }
        }

        // 2.5 上下文专项复制
        if let Some(link) = &snap.link {
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "copy-link-addr",
                label: "复制链接地址".into(),
                shortcut: None,
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::CopyLinkAddress(link.target.clone()),
            }));
        }
        if let Some(em) = &snap.emoji {
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "copy-emoji",
                label: format!("复制 '{}'", em.glyph),
                shortcut: None,
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::CopyEmoji(em.glyph.clone()),
            }));
        }
        if let Some(img) = &snap.image
            && img.can_copy_bitmap()
        {
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "copy-image-bmp",
                label: "拷贝图片".into(),
                shortcut: None,
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::CopyImageBitmap,
            }));
        }

        // 2.6 复制／粘贴为… 二级子菜单
        if let Some(sub) = build_copy_paste_as_submenu(snap, shortcuts) {
            rows.push(ContextMenuRow::Submenu(sub));
        }

        // 2.7 代码块工具（普通代码块或图表源码编辑态）
        if let Some(cb) = &snap.code_block
            && cb.is_editing_source
        {
            rows.push(ContextMenuRow::Divider);
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "code-copy-body",
                label: "复制代码块内容".into(),
                shortcut: None,
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::CopyCodeBlockContent(cb.content.clone()),
            }));
            if !ro {
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "code-indent-sel",
                    label: "为选中内容调整缩进".into(),
                    shortcut: None,
                    checked: None,
                    disabled: !cb.has_selection_in_code,
                    danger: false,
                    action: ContextMenuAction::AutoIndentCodeBlock {
                        block_start: cb.range.start,
                        selected_only: true,
                    },
                }));
                rows.push(ContextMenuRow::Item(ActionRow {
                    id: "code-indent-all",
                    label: "为整个代码块调整缩进".into(),
                    shortcut: None,
                    checked: None,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::AutoIndentCodeBlock {
                        block_start: cb.range.start,
                        selected_only: false,
                    },
                }));
            }
        }

        // 2.8 媒体另存为
        if let Some(kind) = snap.save_media {
            let disabled = match kind {
                SaveMediaKind::Image => snap
                    .image
                    .as_ref()
                    .is_none_or(|img| !img.can_copy_bitmap()),
                SaveMediaKind::Diagram | SaveMediaKind::Math => false,
            };
            rows.push(ContextMenuRow::Divider);
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "save-media-as",
                label: kind.menu_label().into(),
                shortcut: None,
                checked: None,
                disabled,
                danger: false,
                action: ContextMenuAction::SaveMediaAs(kind),
            }));
        }

        // 2.9 行内格式紧凑行（非字面块）
        if !ro && snap.inline_allowed {
            rows.push(ContextMenuRow::Divider);
            rows.push(ContextMenuRow::CompactStrip(vec![
                CompactBtn {
                    id: "fmt-bold",
                    icon: icons::BOLD,
                    tooltip: "加粗".into(),
                    shortcut: sc(ShortcutCommandId::FormatBold),
                    active: snap.inline_bold,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Bold),
                },
                CompactBtn {
                    id: "fmt-italic",
                    icon: icons::ITALIC,
                    tooltip: "斜体".into(),
                    shortcut: sc(ShortcutCommandId::FormatItalic),
                    active: snap.inline_italic,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Italic),
                },
                CompactBtn {
                    id: "fmt-code",
                    icon: icons::CODE,
                    tooltip: "代码".into(),
                    shortcut: sc(ShortcutCommandId::FormatInlineCode),
                    active: snap.inline_code,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Code),
                },
                CompactBtn {
                    id: "fmt-link",
                    icon: icons::LINK,
                    tooltip: "超链接".into(),
                    shortcut: sc(ShortcutCommandId::FormatInsertLink),
                    active: snap.inline_link,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Link),
                },
            ]));
        }

        // 2.10 块包裹紧凑行（表格内禁用）
        if !ro && snap.block_wrap_allowed {
            let wrap_disabled = snap.table.is_some();
            rows.push(ContextMenuRow::Divider);
            rows.push(ContextMenuRow::CompactStrip(vec![
                CompactBtn {
                    id: "wrap-quote",
                    icon: icons::QUOTE,
                    tooltip: "引用".into(),
                    shortcut: sc(ShortcutCommandId::FormatQuote),
                    active: snap.in_quote,
                    disabled: wrap_disabled,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Quote),
                },
                CompactBtn {
                    id: "wrap-ol",
                    icon: icons::LIST_ORDERED,
                    tooltip: "有序列表".into(),
                    shortcut: sc(ShortcutCommandId::FormatOrderedList),
                    active: snap.in_list == Some(ToolbarListKind::Ordered),
                    disabled: wrap_disabled,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::OrderedList),
                },
                CompactBtn {
                    id: "wrap-ul",
                    icon: icons::LIST_BULLET,
                    tooltip: "无序列表".into(),
                    shortcut: sc(ShortcutCommandId::FormatUnorderedList),
                    active: snap.in_list == Some(ToolbarListKind::Unordered),
                    disabled: wrap_disabled,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::UnorderedList),
                },
                CompactBtn {
                    id: "wrap-task",
                    icon: icons::LIST_CHECK,
                    tooltip: "任务列表".into(),
                    shortcut: None,
                    active: snap.in_list == Some(ToolbarListKind::Task),
                    disabled: wrap_disabled,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::TaskList),
                },
            ]));
        }

        // 2.11 缩进紧凑行（引用或列表内）
        if !ro && (snap.in_quote || snap.in_list.is_some()) {
            rows.push(ContextMenuRow::CompactStrip(vec![
                CompactBtn {
                    id: "indent-out",
                    icon: icons::OUTDENT,
                    tooltip: "减少缩进".into(),
                    shortcut: sc(ShortcutCommandId::FormatOutdent),
                    active: false,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Outdent),
                },
                CompactBtn {
                    id: "indent-in",
                    icon: icons::INDENT,
                    tooltip: "增加缩进".into(),
                    shortcut: sc(ShortcutCommandId::FormatIndent),
                    active: false,
                    disabled: false,
                    danger: false,
                    action: ContextMenuAction::Format(FormatCmd::Indent),
                },
            ]));
        }

        // 2.12 表格二级子菜单
        if let Some(tbl) = &snap.table
            && let Some(sub) = build_table_submenu(tbl, ro, shortcuts)
        {
            rows.push(ContextMenuRow::Divider);
            rows.push(ContextMenuRow::Submenu(sub));
        }

        // 2.13 段落样式二级子菜单 + 插入二级子菜单
        if !ro {
            rows.push(ContextMenuRow::Divider);
            if snap.paragraph_style_allowed {
                rows.push(ContextMenuRow::Submenu(build_block_style_submenu(
                    snap, shortcuts,
                )));
            }
            rows.push(ContextMenuRow::Submenu(build_insert_submenu(
                snap, shortcuts,
            )));
        }

        // 2.14 删除块（非普通段落且非标题块）
        if !ro && snap.block_kind.is_deletable_block() {
            rows.push(ContextMenuRow::Divider);
            rows.push(ContextMenuRow::Item(ActionRow {
                id: "delete-block",
                label: format!("删除{}", snap.block_kind.label()),
                shortcut: None,
                checked: None,
                disabled: false,
                danger: true,
                action: ContextMenuAction::DeleteBlock(snap.block_range.clone()),
            }));
        }

        Self {
            rows: clean_main_dividers(rows),
        }
    }

    pub fn estimated_height(&self) -> f32 {
        let content: f32 = self
            .rows
            .iter()
            .map(|r| match r {
                ContextMenuRow::CompactStrip(_) => ROW_STRIP_H,
                ContextMenuRow::Item(_) | ContextMenuRow::Submenu(_) => ROW_ITEM_H,
                ContextMenuRow::Divider => ROW_DIVIDER_H,
            })
            .sum();
        content + MENU_PAD * 2.0 + 2.0
    }

    pub fn row_offset_y(&self, target_row: usize) -> f32 {
        let mut y = MENU_PAD;
        for row in self.rows.iter().take(target_row) {
            y += match row {
                ContextMenuRow::CompactStrip(_) => ROW_STRIP_H,
                ContextMenuRow::Item(_) | ContextMenuRow::Submenu(_) => ROW_ITEM_H,
                ContextMenuRow::Divider => ROW_DIVIDER_H,
            };
        }
        y
    }
}

fn clean_main_dividers(rows: Vec<ContextMenuRow>) -> Vec<ContextMenuRow> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if matches!(row, ContextMenuRow::Divider) {
            if out.is_empty() || matches!(out.last(), Some(ContextMenuRow::Divider)) {
                continue;
            }
        }
        out.push(row);
    }
    while matches!(out.last(), Some(ContextMenuRow::Divider)) {
        out.pop();
    }
    out
}

fn clean_submenu_dividers(entries: Vec<SubmenuEntry>) -> Vec<SubmenuEntry> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if matches!(entry, SubmenuEntry::Divider) {
            if out.is_empty() || matches!(out.last(), Some(SubmenuEntry::Divider)) {
                continue;
            }
        }
        out.push(entry);
    }
    while matches!(out.last(), Some(SubmenuEntry::Divider)) {
        out.pop();
    }
    out
}

fn submenu_estimated_height(entries: &[SubmenuEntry]) -> f32 {
    let content: f32 = entries
        .iter()
        .map(|e| match e {
            SubmenuEntry::Item(_) => ROW_ITEM_H,
            SubmenuEntry::Divider => ROW_DIVIDER_H,
        })
        .sum();
    content + MENU_PAD * 2.0 + 2.0
}

fn build_zoom_image_submenu(img: &crate::features::editor::ContextImage) -> ContextMenuRow {
    let current = img.zoom_percent.unwrap_or(100);
    let mut entries = Vec::new();
    for (idx, &pct) in [25u16, 33, 50, 67, 80, 100, 150, 200].iter().enumerate() {
        if pct == 100 || pct == 150 {
            entries.push(SubmenuEntry::Divider);
        }
        let id: &'static str = match idx {
            0 => "zoom-25",
            1 => "zoom-33",
            2 => "zoom-50",
            3 => "zoom-67",
            4 => "zoom-80",
            5 => "zoom-100",
            6 => "zoom-150",
            _ => "zoom-200",
        };
        entries.push(SubmenuEntry::Item(ActionRow {
            id,
            label: format!("{pct}%"),
            shortcut: None,
            checked: Some(current == pct),
            disabled: false,
            danger: false,
            action: ContextMenuAction::ZoomImage {
                range: img.range.clone(),
                percent: pct,
            },
        }));
    }
    ContextMenuRow::Submenu(SubmenuRow {
        id: SubmenuId::ZoomImage,
        label: "缩放图片".into(),
        width: SUBMENU_ZOOM_W,
        entries: clean_submenu_dividers(entries),
    })
}

fn build_switch_image_syntax_submenu(
    img: &crate::features::editor::ContextImage,
) -> ContextMenuRow {
    ContextMenuRow::Submenu(SubmenuRow {
        id: SubmenuId::SwitchImageSyntax,
        label: "转换图片语法".into(),
        width: SUBMENU_SWITCH_SYNTAX_W,
        entries: vec![
            SubmenuEntry::Item(ActionRow {
                id: "img-syn-md",
                label: "Markdown  ![alt](src)".into(),
                shortcut: None,
                checked: Some(!img.is_html),
                disabled: false,
                danger: false,
                action: ContextMenuAction::SwitchImageSyntax {
                    range: img.range.clone(),
                    to_html: false,
                },
            }),
            SubmenuEntry::Item(ActionRow {
                id: "img-syn-html",
                label: "HTML  <img src=\"...\" />".into(),
                shortcut: None,
                checked: Some(img.is_html),
                disabled: false,
                danger: false,
                action: ContextMenuAction::SwitchImageSyntax {
                    range: img.range.clone(),
                    to_html: true,
                },
            }),
        ],
    })
}

fn build_copy_paste_as_submenu(
    snap: &EditorContextSnapshot,
    shortcuts: &ResolvedShortcuts,
) -> Option<SubmenuRow> {
    let sc = |id: ShortcutCommandId| shortcuts.primary_display(id);
    let mut entries = Vec::new();

    if let Some(math) = &snap.math {
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "math-copy-img",
            label: "复制为图片".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyMathAsImage,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "math-copy-word",
            label: "复制到 MS Word".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyMathToMsWord,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "math-copy-mml",
            label: "复制为 MathML".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyMathAsMathMl,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "math-copy-tex",
            label: "复制为 Tex 代码".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyMathAsTex(math.tex.clone()),
        }));
    } else if snap.code_block.as_ref().is_some_and(|c| c.is_diagram) {
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "diag-copy-md",
            label: "复制为 Markdown".into(),
            shortcut: Some("Ctrl+Shift+C".into()),
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyAsMarkdown,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "diag-copy-html",
            label: "复制为 HTML 代码".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyDiagramAsHtml,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "diag-copy-clean",
            label: "复制内容并简化格式".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyWithoutThemeStyling,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "diag-copy-plain",
            label: "复制为纯文本".into(),
            shortcut: sc(ShortcutCommandId::EditCopyPlain),
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyAsPlain,
        }));
        entries.push(SubmenuEntry::Divider);
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "diag-copy-img",
            label: "复制为图片".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyDiagramAsImage,
        }));
        if !snap.readonly {
            entries.push(SubmenuEntry::Divider);
            entries.push(SubmenuEntry::Item(ActionRow {
                id: "diag-paste-plain",
                label: "粘贴为纯文本".into(),
                shortcut: Some("Ctrl+Shift+V".into()),
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::PastePlain,
            }));
        }
    } else {
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "copy-as-md",
            label: "复制为 Markdown".into(),
            shortcut: Some("Ctrl+Shift+C".into()),
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyAsMarkdown,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "copy-as-html",
            label: "复制为 HTML 代码".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyAsHtml,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "copy-clean",
            label: "复制内容并简化格式".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyWithoutThemeStyling,
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "copy-as-plain",
            label: "复制为纯文本".into(),
            shortcut: sc(ShortcutCommandId::EditCopyPlain),
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::CopyAsPlain,
        }));
        if !snap.readonly {
            entries.push(SubmenuEntry::Divider);
            entries.push(SubmenuEntry::Item(ActionRow {
                id: "paste-as-plain",
                label: "粘贴为纯文本".into(),
                shortcut: Some("Ctrl+Shift+V".into()),
                checked: None,
                disabled: false,
                danger: false,
                action: ContextMenuAction::PastePlain,
            }));
        }
    }

    let entries = clean_submenu_dividers(entries);
    if entries.is_empty() {
        return None;
    }
    Some(SubmenuRow {
        id: SubmenuId::CopyPasteAs,
        label: if snap.readonly {
            "复制为…".into()
        } else {
            "复制／粘贴为…".into()
        },
        width: 232.0,
        entries,
    })
}

fn build_table_submenu(
    tbl: &crate::features::editor::ContextTable,
    readonly: bool,
    shortcuts: &ResolvedShortcuts,
) -> Option<SubmenuRow> {
    let sc = |id: ShortcutCommandId| shortcuts.primary_display(id);
    let act = |action: TableContextAction| ContextMenuAction::Table {
        range: tbl.range.clone(),
        cell: (tbl.row, tbl.col),
        action,
    };

    let mut entries = Vec::new();
    if !readonly {
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-row-above",
            label: "上方插入行".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: act(TableContextAction::InsertRowAbove),
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-row-below",
            label: "下方插入行".into(),
            shortcut: sc(ShortcutCommandId::EditExitCodeBlock),
            checked: None,
            disabled: false,
            danger: false,
            action: act(TableContextAction::InsertRowBelow),
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-col-left",
            label: "左侧插入列".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: act(TableContextAction::InsertColBefore),
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-col-right",
            label: "右侧插入列".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: act(TableContextAction::InsertColAfter),
        }));
        entries.push(SubmenuEntry::Divider);
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-move-up",
            label: "上移该行".into(),
            shortcut: Some("Alt+↑".into()),
            checked: None,
            disabled: !tbl.can_move_row_up(),
            danger: false,
            action: act(TableContextAction::MoveRowUp),
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-move-down",
            label: "下移该行".into(),
            shortcut: Some("Alt+↓".into()),
            checked: None,
            disabled: !tbl.can_move_row_down(),
            danger: false,
            action: act(TableContextAction::MoveRowDown),
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-move-left",
            label: "左移该列".into(),
            shortcut: Some("Alt+←".into()),
            checked: None,
            disabled: !tbl.can_move_col_left(),
            danger: false,
            action: act(TableContextAction::MoveColLeft),
        }));
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-move-right",
            label: "右移该列".into(),
            shortcut: Some("Alt+→".into()),
            checked: None,
            disabled: !tbl.can_move_col_right(),
            danger: false,
            action: act(TableContextAction::MoveColRight),
        }));
        if tbl.can_delete_row() || tbl.can_delete_col() {
            entries.push(SubmenuEntry::Divider);
            if tbl.can_delete_row() {
                entries.push(SubmenuEntry::Item(ActionRow {
                    id: "tbl-del-row",
                    label: "删除行".into(),
                    shortcut: sc(ShortcutCommandId::TableDeleteRow),
                    checked: None,
                    disabled: false,
                    danger: false,
                    action: act(TableContextAction::DeleteRow),
                }));
            }
            if tbl.can_delete_col() {
                entries.push(SubmenuEntry::Item(ActionRow {
                    id: "tbl-del-col",
                    label: "删除列".into(),
                    shortcut: None,
                    checked: None,
                    disabled: false,
                    danger: false,
                    action: act(TableContextAction::DeleteCol),
                }));
            }
        }
        entries.push(SubmenuEntry::Divider);
    }

    entries.push(SubmenuEntry::Item(ActionRow {
        id: "tbl-copy",
        label: "复制表格".into(),
        shortcut: None,
        checked: None,
        disabled: false,
        danger: false,
        action: act(TableContextAction::CopyTable),
    }));

    if !readonly {
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-reformat",
            label: "格式化表格源码".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: false,
            action: act(TableContextAction::ReformatTable),
        }));
        entries.push(SubmenuEntry::Divider);
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "tbl-delete",
            label: "删除表格".into(),
            shortcut: None,
            checked: None,
            disabled: false,
            danger: true,
            action: act(TableContextAction::DeleteTable),
        }));
    }

    let entries = clean_submenu_dividers(entries);
    if entries.is_empty() {
        return None;
    }
    Some(SubmenuRow {
        id: SubmenuId::Table,
        label: "表格".into(),
        width: SUBMENU_DEFAULT_W,
        entries,
    })
}

fn build_block_style_submenu(
    snap: &EditorContextSnapshot,
    shortcuts: &ResolvedShortcuts,
) -> SubmenuRow {
    let sc = |id: ShortcutCommandId| shortcuts.primary_display(id);
    let headings = [
        (1u8, "一级标题", "blk-h1", ShortcutCommandId::FormatHeading1),
        (2, "二级标题", "blk-h2", ShortcutCommandId::FormatHeading2),
        (3, "三级标题", "blk-h3", ShortcutCommandId::FormatHeading3),
        (4, "四级标题", "blk-h4", ShortcutCommandId::FormatHeading4),
        (5, "五级标题", "blk-h5", ShortcutCommandId::FormatHeading5),
        (6, "六级标题", "blk-h6", ShortcutCommandId::FormatHeading6),
    ];
    let mut entries = Vec::with_capacity(8);
    for (lvl, label, id, cmd_id) in headings {
        entries.push(SubmenuEntry::Item(ActionRow {
            id,
            label: label.into(),
            shortcut: sc(cmd_id),
            checked: Some(snap.heading_level == Some(lvl)),
            disabled: !snap.headings_allowed,
            danger: false,
            action: ContextMenuAction::Format(FormatCmd::Heading(lvl)),
        }));
    }
    entries.push(SubmenuEntry::Divider);
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "blk-para",
        label: "段落".into(),
        shortcut: sc(ShortcutCommandId::FormatParagraph),
        checked: Some(snap.block_kind == crate::features::editor::ContextBlockKind::Paragraph),
        disabled: false,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::Paragraph),
    }));
    SubmenuRow {
        id: SubmenuId::BlockStyle,
        label: snap.block_kind.label().into(),
        width: 196.0,
        entries,
    }
}

fn build_insert_submenu(
    snap: &EditorContextSnapshot,
    shortcuts: &ResolvedShortcuts,
) -> SubmenuRow {
    let sc = |id: ShortcutCommandId| shortcuts.primary_display(id);
    let mut entries = Vec::new();
    if snap.inline_allowed {
        entries.push(SubmenuEntry::Item(ActionRow {
            id: "ins-img",
            label: "图像".into(),
            shortcut: sc(ShortcutCommandId::InsertPicture),
            checked: None,
            disabled: false,
            danger: false,
            action: ContextMenuAction::InsertImageDialog,
        }));
        entries.push(SubmenuEntry::Divider);
    }
    let block_disabled = snap.in_front_matter;
    let def_disabled = snap.in_footnote_or_link_def || snap.in_front_matter;
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-footnote",
        label: "脚注".into(),
        shortcut: None,
        checked: None,
        disabled: def_disabled,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::InsertFootnote),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-link-ref",
        label: "链接引用".into(),
        shortcut: None,
        checked: None,
        disabled: def_disabled,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::InsertLinkReference),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-hr",
        label: "水平分割线".into(),
        shortcut: None,
        checked: None,
        disabled: !snap.inline_allowed || snap.table.is_some(),
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::HorizontalRule),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-table",
        label: "表格".into(),
        shortcut: sc(ShortcutCommandId::InsertTable),
        checked: None,
        disabled: block_disabled,
        danger: false,
        action: ContextMenuAction::InsertTableModal,
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-code",
        label: "代码块".into(),
        shortcut: sc(ShortcutCommandId::InsertCodeFence),
        checked: None,
        disabled: block_disabled,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::CodeFence),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-math",
        label: "公式块".into(),
        shortcut: sc(ShortcutCommandId::InsertMathBlock),
        checked: None,
        disabled: block_disabled,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::MathBlock),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-toc",
        label: "内容目录".into(),
        shortcut: None,
        checked: None,
        disabled: block_disabled,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::InsertToc),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-fm",
        label: "YAML Front Matter".into(),
        shortcut: None,
        checked: None,
        disabled: snap.in_front_matter,
        danger: false,
        action: ContextMenuAction::InsertFrontMatter,
    }));
    entries.push(SubmenuEntry::Divider);
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-para-before",
        label: "段落（上方）".into(),
        shortcut: None,
        checked: None,
        disabled: snap.in_front_matter,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::InsertParagraphBefore),
    }));
    entries.push(SubmenuEntry::Item(ActionRow {
        id: "ins-para-after",
        label: "段落（下方）".into(),
        shortcut: None,
        checked: None,
        disabled: false,
        danger: false,
        action: ContextMenuAction::Format(FormatCmd::InsertParagraphAfter),
    }));

    SubmenuRow {
        id: SubmenuId::Insert,
        label: "插入".into(),
        width: 220.0,
        entries: clean_submenu_dividers(entries),
    }
}

/// 键盘导航激活结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavActivate {
    None,
    OpenedSubmenu,
    Run(ContextMenuAction),
}

/// 菜单纯状态键盘导航机（支持主菜单上下、紧凑行左右及比例映射、二级子菜单展开/收起与逐层 Esc）。
#[derive(Clone, Debug, Default)]
pub struct ContextMenuNav {
    pub focus_row: Option<usize>,
    pub focus_col: usize,
    pub open_submenu: Option<(usize, SubmenuId)>,
    pub submenu_focus: Option<usize>,
}

impl ContextMenuNav {
    fn row_is_focusable(row: &ContextMenuRow) -> bool {
        match row {
            ContextMenuRow::Divider => false,
            ContextMenuRow::Item(item) => !item.disabled,
            ContextMenuRow::Submenu(sub) => sub
                .entries
                .iter()
                .any(|e| matches!(e, SubmenuEntry::Item(i) if !i.disabled)),
            ContextMenuRow::CompactStrip(btns) => btns.iter().any(|b| !b.disabled),
        }
    }

    fn nearest_enabled_col(btns: &[CompactBtn], desired: usize) -> Option<usize> {
        if btns.is_empty() {
            return None;
        }
        let clamped = desired.min(btns.len() - 1);
        if !btns[clamped].disabled {
            return Some(clamped);
        }
        for dist in 1..btns.len() {
            if clamped + dist < btns.len() && !btns[clamped + dist].disabled {
                return Some(clamped + dist);
            }
            if let Some(left) = clamped.checked_sub(dist)
                && !btns[left].disabled
            {
                return Some(left);
            }
        }
        None
    }

    fn first_enabled_submenu_entry(entries: &[SubmenuEntry]) -> Option<usize> {
        entries
            .iter()
            .position(|e| matches!(e, SubmenuEntry::Item(i) if !i.disabled))
    }

    /// 上下移动（`delta = -1` 向上，`+1` 向下）。
    pub fn move_vertical(&mut self, model: &ContextMenuModel, delta: isize) {
        if let Some((parent_idx, _)) = self.open_submenu
            && let Some(ContextMenuRow::Submenu(sub)) = model.rows.get(parent_idx)
            && self.submenu_focus.is_some()
        {
            let len = sub.entries.len();
            if len == 0 {
                return;
            }
            let cur = self.submenu_focus.unwrap_or(0);
            for step in 1..=len {
                let next = if delta >= 0 {
                    (cur + step) % len
                } else {
                    (cur + len - step) % len
                };
                if matches!(sub.entries[next], SubmenuEntry::Item(ref i) if !i.disabled) {
                    self.submenu_focus = Some(next);
                    return;
                }
            }
            return;
        }

        let len = model.rows.len();
        if len == 0 {
            return;
        }
        let prev_ratio: f32 = self
            .focus_row
            .and_then(|r| match model.rows.get(r) {
                Some(ContextMenuRow::CompactStrip(btns)) if !btns.is_empty() => {
                    Some((self.focus_col as f32 + 0.5) / btns.len() as f32)
                }
                _ => None,
            })
            .unwrap_or(0.0);

        let start = match self.focus_row {
            Some(cur) => cur,
            None => {
                if delta >= 0 {
                    len - 1
                } else {
                    0
                }
            }
        };

        for step in 1..=len {
            let next = if delta >= 0 {
                (start + step) % len
            } else {
                (start + len - step) % len
            };
            if Self::row_is_focusable(&model.rows[next]) {
                self.focus_row = Some(next);
                if let ContextMenuRow::CompactStrip(btns) = &model.rows[next] {
                    let mapped = (prev_ratio * btns.len() as f32).floor() as usize;
                    self.focus_col = Self::nearest_enabled_col(btns, mapped).unwrap_or(0);
                } else {
                    self.focus_col = 0;
                }
                if self.open_submenu.is_some_and(|(p, _)| p != next) {
                    self.open_submenu = None;
                    self.submenu_focus = None;
                }
                return;
            }
        }
    }

    /// 左右移动（紧凑行内横移 / 展开或收起二级子菜单）。
    pub fn move_horizontal(&mut self, model: &ContextMenuModel, delta: isize) {
        if delta < 0 && self.open_submenu.is_some() && self.submenu_focus.is_some() {
            self.open_submenu = None;
            self.submenu_focus = None;
            return;
        }
        let Some(row_idx) = self.focus_row else {
            return;
        };
        match model.rows.get(row_idx) {
            Some(ContextMenuRow::CompactStrip(btns)) if !btns.is_empty() => {
                let len = btns.len();
                let cur = self.focus_col.min(len - 1);
                for step in 1..=len {
                    let next = if delta >= 0 {
                        (cur + step) % len
                    } else {
                        (cur + len - step) % len
                    };
                    if !btns[next].disabled {
                        self.focus_col = next;
                        return;
                    }
                }
            }
            Some(ContextMenuRow::Submenu(sub)) if delta > 0 => {
                self.open_submenu = Some((row_idx, sub.id));
                self.submenu_focus = Self::first_enabled_submenu_entry(&sub.entries);
            }
            _ => {}
        }
    }

    /// 回车执行当前聚焦项或展开二级子菜单。
    pub fn activate(&mut self, model: &ContextMenuModel) -> NavActivate {
        if let Some((parent_idx, _)) = self.open_submenu
            && let Some(sub_idx) = self.submenu_focus
            && let Some(ContextMenuRow::Submenu(sub)) = model.rows.get(parent_idx)
            && let Some(SubmenuEntry::Item(item)) = sub.entries.get(sub_idx)
            && !item.disabled
        {
            return NavActivate::Run(item.action.clone());
        }
        let Some(row_idx) = self.focus_row else {
            return NavActivate::None;
        };
        match model.rows.get(row_idx) {
            Some(ContextMenuRow::CompactStrip(btns)) => {
                if let Some(btn) = btns.get(self.focus_col)
                    && !btn.disabled
                {
                    return NavActivate::Run(btn.action.clone());
                }
                NavActivate::None
            }
            Some(ContextMenuRow::Item(item)) if !item.disabled => {
                NavActivate::Run(item.action.clone())
            }
            Some(ContextMenuRow::Submenu(sub)) => {
                self.open_submenu = Some((row_idx, sub.id));
                self.submenu_focus = Self::first_enabled_submenu_entry(&sub.entries);
                NavActivate::OpenedSubmenu
            }
            _ => NavActivate::None,
        }
    }

    /// Esc 逐层关闭：若二级子菜单展开则仅关闭子菜单并返回 `true`；否则返回 `false` 通知外层关闭主菜单。
    pub fn escape(&mut self) -> bool {
        if self.open_submenu.is_some() {
            self.open_submenu = None;
            self.submenu_focus = None;
            return true;
        }
        false
    }
}

/// 计算主菜单防裁切原点坐标。
pub fn compute_menu_origin(
    anchor: Point<Pixels>,
    menu_w: f32,
    menu_h: f32,
    viewport: Size<Pixels>,
) -> Point<Pixels> {
    let vw = f32::from(viewport.width);
    let vh = f32::from(viewport.height);
    let max_x = (vw - menu_w - VIEWPORT_MARGIN).max(VIEWPORT_MARGIN);
    let max_y = (vh - menu_h - VIEWPORT_MARGIN).max(VIEWPORT_MARGIN);
    let x = f32::from(anchor.x).clamp(VIEWPORT_MARGIN, max_x);
    let y = f32::from(anchor.y).clamp(VIEWPORT_MARGIN, max_y);
    point(px(x), px(y))
}

fn bounds_hit(bounds: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
    f32::from(bounds.size.width) > 0.0
        && f32::from(bounds.size.height) > 0.0
        && bounds.contains(&pos)
}

/// 计算二级子菜单原点坐标（右侧空间不足时自动向左侧翻转，底部超出时向上对齐）。
pub fn compute_submenu_origin(
    parent_origin: Point<Pixels>,
    parent_w: f32,
    row_offset_y: f32,
    sub_w: f32,
    sub_h: f32,
    viewport: Size<Pixels>,
) -> Point<Pixels> {
    let px_x = f32::from(parent_origin.x);
    let px_y = f32::from(parent_origin.y);
    let vw = f32::from(viewport.width);
    let vh = f32::from(viewport.height);

    let x = if px_x + parent_w + SUBMENU_GAP + sub_w + VIEWPORT_MARGIN <= vw {
        px_x + parent_w + SUBMENU_GAP
    } else {
        (px_x - sub_w - SUBMENU_GAP).max(VIEWPORT_MARGIN)
    };
    let max_y = (vh - sub_h - VIEWPORT_MARGIN).max(VIEWPORT_MARGIN);
    let y = (px_y + row_offset_y - 4.0).clamp(VIEWPORT_MARGIN, max_y);
    point(px(x), px(y))
}

/// 计算二级子菜单垂直坐标：优先使用实测主菜单与触发行边界使首项与父行水平齐平，首帧回退估算行偏移。
pub fn submenu_top_offset(
    main_bounds: Bounds<Pixels>,
    row_bounds: Bounds<Pixels>,
    origin_y: f32,
    sub_h: f32,
    fallback_row_y: f32,
    viewport_h: f32,
) -> f32 {
    let row_top_rel = if f32::from(main_bounds.size.height) > 0.0
        && f32::from(row_bounds.size.height) > 0.0
    {
        f32::from(row_bounds.top()) - f32::from(main_bounds.top())
    } else {
        fallback_row_y
    };
    let max_y = (viewport_h - sub_h - VIEWPORT_MARGIN).max(VIEWPORT_MARGIN);
    (origin_y + row_top_rel - (MENU_PAD + 1.0)).clamp(VIEWPORT_MARGIN, max_y)
}

/// `Workspace` 持有的编辑区右键菜单运行态。
pub struct EditorContextMenuState {
    pub open: bool,
    pub target_tab: Option<super::files::TabId>,
    pub anchor: Point<Pixels>,
    pub snapshot: EditorContextSnapshot,
    pub model: ContextMenuModel,
    pub nav: ContextMenuNav,
    pub focus: FocusHandle,
    pub main_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
    submenu_row_bounds: [Rc<Cell<Bounds<Pixels>>>; 6],
}

impl EditorContextMenuState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            open: false,
            target_tab: None,
            anchor: point(px(0.), px(0.)),
            snapshot: EditorContextSnapshot::default(),
            model: ContextMenuModel::default(),
            nav: ContextMenuNav::default(),
            focus: cx.focus_handle(),
            main_bounds: Rc::new(Cell::new(Bounds::default())),
            submenu_bounds: Rc::new(Cell::new(Bounds::default())),
            submenu_row_bounds: std::array::from_fn(|_| Rc::new(Cell::new(Bounds::default()))),
        }
    }

    fn submenu_row_bounds(&self, id: SubmenuId) -> Rc<Cell<Bounds<Pixels>>> {
        let idx = match id {
            SubmenuId::CopyPasteAs => 0,
            SubmenuId::Table => 1,
            SubmenuId::BlockStyle => 2,
            SubmenuId::Insert => 3,
            SubmenuId::ZoomImage => 4,
            SubmenuId::SwitchImageSyntax => 5,
        };
        self.submenu_row_bounds[idx].clone()
    }

    fn clear_submenu_row_bounds(&self) {
        for slot in &self.submenu_row_bounds {
            slot.set(Bounds::default());
        }
    }

    pub fn contains_point(&self, pos: Point<Pixels>) -> bool {
        bounds_hit(self.main_bounds.get(), pos) || bounds_hit(self.submenu_bounds.get(), pos)
    }

    pub fn prepare_open(
        &mut self,
        anchor: Point<Pixels>,
        snapshot: EditorContextSnapshot,
        shortcuts: &ResolvedShortcuts,
    ) {
        self.model = ContextMenuModel::build(&snapshot, shortcuts);
        self.snapshot = snapshot;
        self.anchor = anchor;
        self.nav = ContextMenuNav::default();
        self.main_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.clear_submenu_row_bounds();
        self.open = !self.model.rows.is_empty();
    }

    pub fn close(&mut self, cx: &mut App) {
        self.open = false;
        self.target_tab = None;
        self.nav = ContextMenuNav::default();
        self.main_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.clear_submenu_row_bounds();
        dismiss_tooltip(cx);
    }

    pub fn render(
        &self,
        viewport: Size<Pixels>,
        entity: &Entity<Workspace>,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if !self.open || self.model.rows.is_empty() {
            return None;
        }
        let theme = *cx.theme();
        let main_h = self.model.estimated_height();
        let origin = compute_menu_origin(self.anchor, MAIN_MENU_W, main_h, viewport);

        let mut surface = MenuSurface::new("editor-context-menu-surface")
            .width(MAIN_MENU_W)
            .padding(MENU_PAD)
            .radius(8.)
            .elevate(false);

        for (row_idx, row) in self.model.rows.iter().enumerate() {
            match row {
                ContextMenuRow::Divider => {
                    surface = surface.child(
                        div()
                            .h(px(1.))
                            .my(px(4.))
                            .mx(px(4.))
                            .bg(theme.borders.subtle),
                    );
                }
                ContextMenuRow::CompactStrip(btns) => {
                    surface = surface.child(render_compact_strip(
                        row_idx,
                        btns,
                        self.nav.focus_row == Some(row_idx),
                        self.nav.focus_col,
                        entity,
                        theme,
                        cx,
                    ));
                }
                ContextMenuRow::Item(item) => {
                    let action = item.action.clone();
                    let click_ent = entity.clone();
                    let hover_ent = entity.clone();
                    let focused = self.nav.focus_row == Some(row_idx)
                        && self.nav.submenu_focus.is_none();
                    let active = item.checked == Some(true);
                    let mut mi = MenuItem::new((item.id, row_idx), item.label.clone())
                        .height(ROW_ITEM_H)
                        .selected(active || focused)
                        .disabled(item.disabled)
                        .danger(item.danger)
                        .on_hover(move |&hovered, _, cx| {
                            if hovered {
                                hover_ent.update(cx, |ws, cx| {
                                    let nav = &mut ws.editor_context_menu.nav;
                                    if nav.open_submenu.is_some()
                                        || nav.focus_row.is_some()
                                        || nav.submenu_focus.is_some()
                                    {
                                        nav.focus_row = None;
                                        nav.open_submenu = None;
                                        nav.submenu_focus = None;
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .on_click(move |_, window, cx| {
                            let act = action.clone();
                            click_ent.update(cx, |ws, cx| {
                                ws.execute_editor_context_action(act, window, cx);
                            });
                        });
                    if let Some(sc) = &item.shortcut {
                        mi = mi.shortcut(sc.clone());
                    }
                    if let Some(chk) = item.checked {
                        mi = mi.checkmark(chk);
                    }
                    surface = surface.child(mi);
                }
                ContextMenuRow::Submenu(sub) => {
                    let sub_id = sub.id;
                    let hover_ent = entity.clone();
                    let click_ent = entity.clone();
                    let is_open = self
                        .nav
                        .open_submenu
                        .is_some_and(|(p, id)| p == row_idx && id == sub_id);
                    let focused = is_open
                        || (self.nav.focus_row == Some(row_idx)
                            && self.nav.submenu_focus.is_none());
                    let mi = MenuItem::new(("ctx-sub", row_idx), sub.label.clone())
                        .height(ROW_ITEM_H)
                        .selected(focused)
                        .trailing_icon(icons::CHEVRON_RIGHT)
                        .on_hover(move |&hovered, _, cx| {
                            if hovered {
                                hover_ent.update(cx, |ws, cx| {
                                    let nav = &mut ws.editor_context_menu.nav;
                                    if nav.open_submenu != Some((row_idx, sub_id))
                                        || nav.focus_row.is_some()
                                        || nav.submenu_focus.is_some()
                                    {
                                        nav.focus_row = None;
                                        nav.open_submenu = Some((row_idx, sub_id));
                                        nav.submenu_focus = None;
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .on_click(move |_, _, cx| {
                            click_ent.update(cx, |ws, cx| {
                                let nav = &mut ws.editor_context_menu.nav;
                                nav.focus_row = None;
                                nav.open_submenu = Some((row_idx, sub_id));
                                nav.submenu_focus = None;
                                cx.notify();
                            });
                        });
                    let row_bounds_write = self.submenu_row_bounds(sub_id);
                    let row = div()
                        .relative()
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    row_bounds_write.set(bounds);
                                },
                                |_, _, _, _| (),
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(mi);
                    surface = surface.child(row);
                }
            }
        }

        // 渲染当前展开的二级子菜单
        let submenu_el = self.nav.open_submenu.and_then(|(parent_idx, sub_id)| {
            let ContextMenuRow::Submenu(sub) = self.model.rows.get(parent_idx)? else {
                return None;
            };
            if sub.id != sub_id {
                return None;
            }
            let sub_h = submenu_estimated_height(&sub.entries);
            let row_y = self.model.row_offset_y(parent_idx);
            let mut sub_origin =
                compute_submenu_origin(origin, MAIN_MENU_W, row_y, sub.width, sub_h, viewport);
            sub_origin.y = px(submenu_top_offset(
                self.main_bounds.get(),
                self.submenu_row_bounds(sub_id).get(),
                f32::from(origin.y),
                sub_h,
                row_y,
                f32::from(viewport.height),
            ));
            // 正常不重叠时与主菜单共享渲染层（双向无阴影遮挡）；超窄视口被迫重叠时独立抬层防文字透穿。
            let sub_overlaps = f32::from(sub_origin.x) < f32::from(origin.x) + MAIN_MENU_W
                && f32::from(sub_origin.x) + sub.width > f32::from(origin.x);

            let mut sub_surface = MenuSurface::new(("ctx-sub-surface", parent_idx))
                .width(sub.width)
                .padding(MENU_PAD)
                .radius(8.)
                .elevate(sub_overlaps);

            for (entry_idx, entry) in sub.entries.iter().enumerate() {
                match entry {
                    SubmenuEntry::Divider => {
                        sub_surface = sub_surface.child(
                            div()
                                .h(px(1.))
                                .my(px(4.))
                                .mx(px(4.))
                                .bg(theme.borders.subtle),
                        );
                    }
                    SubmenuEntry::Item(item) => {
                        let action = item.action.clone();
                        let click_ent = entity.clone();
                        let hover_ent = entity.clone();
                        let focused = self.nav.submenu_focus == Some(entry_idx);
                        let active = item.checked == Some(true);
                        let mut mi = MenuItem::new(
                            (item.id, parent_idx * 100 + entry_idx),
                            item.label.clone(),
                        )
                        .height(ROW_ITEM_H)
                        .selected(active || focused)
                        .disabled(item.disabled)
                        .danger(item.danger)
                        .on_hover(move |&hovered, _, cx| {
                            if hovered {
                                hover_ent.update(cx, |ws, cx| {
                                    if ws.editor_context_menu.nav.submenu_focus.take().is_some() {
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .on_click(move |_, window, cx| {
                            let act = action.clone();
                            click_ent.update(cx, |ws, cx| {
                                ws.execute_editor_context_action(act, window, cx);
                            });
                        });
                        if let Some(sc) = &item.shortcut {
                            mi = mi.shortcut(sc.clone());
                        }
                        if let Some(chk) = item.checked {
                            mi = mi.checkmark(chk);
                        }
                        sub_surface = sub_surface.child(mi);
                    }
                }
            }

            let submenu_bounds_write = self.submenu_bounds.clone();
            Some(
                div()
                    .absolute()
                    .left(sub_origin.x)
                    .top(sub_origin.y)
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                submenu_bounds_write.set(bounds);
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(sub_surface),
            )
        });

        if submenu_el.is_none() {
            self.submenu_bounds.set(Bounds::default());
        }

        let dismiss_ent = entity.clone();
        let key_ent = entity.clone();
        let focus = self.focus.clone();
        let main_bounds_read = self.main_bounds.clone();
        let main_bounds_write = self.main_bounds.clone();
        let submenu_bounds_read = self.submenu_bounds.clone();

        let main_el = div()
            .id("editor-context-menu-layer")
            .track_focus(&focus)
            .key_context("EditorContextMenu")
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                match key {
                    "up" | "down" | "left" | "right" | "enter" | "escape" => {
                        cx.stop_propagation();
                        key_ent.update(cx, |ws, cx| {
                            ws.handle_context_menu_key(key, window, cx);
                        });
                    }
                    _ => {}
                }
            })
            .on_mouse_down_out(move |event, window, cx| {
                if !bounds_hit(main_bounds_read.get(), event.position)
                    && !bounds_hit(submenu_bounds_read.get(), event.position)
                {
                    dismiss_ent.update(cx, |ws, cx| {
                        ws.close_editor_context_menu(false, window, cx);
                    });
                }
            })
            .absolute()
            .left(origin.x)
            .top(origin.y)
            .child(
                canvas(
                    move |bounds, _, _| {
                        main_bounds_write.set(bounds);
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .inset_0(),
            )
            .child(surface);

        let group = div()
            .absolute()
            .top_0()
            .left_0()
            .child(main_el)
            .when_some(submenu_el, |el, sub| el.child(sub));

        Some(elevate_layer(group).into_any_element())
    }
}

fn render_compact_strip(
    row_idx: usize,
    btns: &[CompactBtn],
    row_focused: bool,
    focused_col: usize,
    entity: &Entity<Workspace>,
    theme: crate::ui::theme::Theme,
    cx: &mut App,
) -> AnyElement {
    let mut strip = div()
        .id(("ctx-strip", row_idx))
        .h(px(ROW_STRIP_H))
        .px(px(2.))
        .flex()
        .items_center()
        .gap(px(4.));

    for (col_idx, btn) in btns.iter().enumerate() {
        let is_focused = row_focused && focused_col == col_idx && !btn.disabled;
        let is_active = btn.active;
        let disabled = btn.disabled;
        let fg = if btn.danger {
            theme.accent.danger
        } else if is_active {
            theme.accent.primary
        } else if is_focused {
            theme.text.primary
        } else {
            theme.text.secondary
        };
        let bg: gpui::Hsla = if is_active {
            fade(theme.accent.primary, 0.14)
        } else if is_focused {
            theme.states.selected.into()
        } else {
            theme.states.hover.into()
        };

        let tooltip_label: SharedString = match &btn.shortcut {
            Some(sc) if !sc.is_empty() => format!("{}  {sc}", btn.tooltip).into(),
            _ => btn.tooltip.clone().into(),
        };

        let mut cell = div()
            .id((btn.id, row_idx * 16 + col_idx))
            .w_full()
            .h(px(26.))
            .rounded(px(6.))
            .bg(bg)
            .text_color(fg)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if disabled {
            cell = cell.opacity(0.38).cursor_default();
        } else {
            let hover_bg: gpui::Hsla = if is_active {
                fade(theme.accent.primary, 0.2)
            } else {
                theme.states.active.into()
            };
            let hover_fg = if is_active {
                theme.accent.primary
            } else {
                theme.text.primary
            };
            let action = btn.action.clone();
            let click_ent = entity.clone();
            let hover_ent = entity.clone();
            cell = cell
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .on_hover(move |&hovered, _, cx| {
                    if hovered {
                        hover_ent.update(cx, |ws, cx| {
                            let nav = &mut ws.editor_context_menu.nav;
                            if nav.open_submenu.is_some()
                                || nav.focus_row.is_some()
                                || nav.submenu_focus.is_some()
                            {
                                nav.focus_row = None;
                                nav.open_submenu = None;
                                nav.submenu_focus = None;
                                cx.notify();
                            }
                        });
                    }
                })
                .on_click(move |_, window, cx| {
                    let act = action.clone();
                    click_ent.update(cx, |ws, cx| {
                        ws.execute_editor_context_action(act, window, cx);
                    });
                });
        }

        // 外层容器承载 attach_anchored_tooltip 的 on_hover，避免与 cell 自身的焦点悬停监听冲突导致 GPUI panic。
        let tip_id = gpui::ElementId::Name(format!("ctx-tip-{row_idx}-{col_idx}").into());
        let wrapped = attach_anchored_tooltip(
            div().id(tip_id.clone()).relative().flex_1().min_w_0(),
            tip_id,
            tooltip_label,
            cx,
        )
        .child(cell.child(icons::inherit(btn.icon, 14.)));
        strip = strip.child(wrapped);
    }

    strip.into_any_element()
}

/// 便捷获取当前全局 `ResolvedShortcuts` 克隆（用于打开右键菜单）。
pub fn current_shortcuts(cx: &App) -> ResolvedShortcuts {
    cx.try_global::<ActiveShortcuts>()
        .map(|s| s.0.clone())
        .unwrap_or_default()
}

/// 由后台显式复制与另存操作读取完整原图。
fn read_context_image_bytes(img: crate::features::editor::ContextImage) -> anyhow::Result<Vec<u8>> {
    match img.resolved {
        Some(pumice_storage::ResolvedPicture::Local(path)) => Ok(std::fs::read(path)?),
        Some(pumice_storage::ResolvedPicture::Remote(url)) => {
            Ok(super::http::fetch_remote_image(&url)?.bytes)
        }
        Some(pumice_storage::ResolvedPicture::DataUri { bytes, .. }) => Ok(bytes),
        None => pumice_storage::decode_data_uri_original(&img.raw_target)
            .ok_or_else(|| anyhow::anyhow!("无法解码嵌入的原图")),
    }
}

pub(super) fn remote_file_name(url: &str, fallback_ext: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let last = without_query.rsplit('/').next().unwrap_or("");
    if !last.is_empty() && last.contains('.') && last.len() <= 120 {
        last.to_owned()
    } else {
        format!("image.{fallback_ext}")
    }
}

impl Workspace {
    /// 打开编辑区右键菜单：先关闭互斥浮层，补全文档级图片目录上下文并聚焦菜单键盘处理层。
    pub(super) fn open_editor_context_menu(
        &mut self,
        mut req: crate::features::editor::EditorContextMenuRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.content_footer.close_word_count(cx);
        self.editor_toolbar.close_menus(cx);
        self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));

        let Some(tab) = self.active_tab() else {
            return;
        };
        let doc_source = tab.editor.read(cx).editor.doc.snapshot().to_string();
        req.snapshot.doc_saved = tab.doc.path.is_some();
        req.snapshot.configured_image_dir = pumice_storage::configured_image_target_dir(
            &self.session.settings.images,
            &doc_source,
            tab.doc.path.as_deref(),
        );
        let shortcuts = current_shortcuts(cx);
        self.editor_context_menu.target_tab = Some(tab.id);
        self.editor_context_menu
            .prepare_open(req.position, req.snapshot, &shortcuts);
        // 必须先同步 preserve_active_caret 再移走焦点，防止 on_blur 抢先收起公式/图表/HTML/图片编辑态。
        self.sync_overlay_blocks(cx);
        if self.editor_context_menu.open {
            self.editor_context_menu.focus.focus(window);
        }
        cx.notify();
    }

    pub(super) fn close_editor_context_menu(
        &mut self,
        restore_editor_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_context_menu.open {
            return;
        }
        self.editor_context_menu.close(cx);
        self.sync_overlay_blocks(cx);
        if restore_editor_focus {
            self.focus_active_editor(window, cx);
        }
        cx.notify();
    }

    pub(super) fn handle_context_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_context_menu.open {
            return;
        }
        let model = self.editor_context_menu.model.clone();
        match key {
            "up" => {
                self.editor_context_menu.nav.move_vertical(&model, -1);
                cx.notify();
            }
            "down" => {
                self.editor_context_menu.nav.move_vertical(&model, 1);
                cx.notify();
            }
            "left" => {
                self.editor_context_menu.nav.move_horizontal(&model, -1);
                cx.notify();
            }
            "right" => {
                self.editor_context_menu.nav.move_horizontal(&model, 1);
                cx.notify();
            }
            "enter" => match self.editor_context_menu.nav.activate(&model) {
                NavActivate::Run(action) => {
                    self.execute_editor_context_action(action, window, cx);
                }
                NavActivate::OpenedSubmenu => {
                    cx.notify();
                }
                NavActivate::None => {}
            },
            "escape" => {
                if self.editor_context_menu.nav.escape() {
                    cx.notify();
                } else {
                    self.close_editor_context_menu(true, window, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn execute_editor_context_action(
        &mut self,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ed) = self
            .active_tab()
            .filter(|tab| self.editor_context_menu.target_tab == Some(tab.id))
            .map(|tab| tab.editor.clone())
        else {
            self.close_editor_context_menu(false, window, cx);
            return;
        };
        let snap = self.editor_context_menu.snapshot.clone();
        self.close_editor_context_menu(false, window, cx);

        match action {
            ContextMenuAction::Cut => {
                ed.update(cx, |ed, cx| ed.cut_selection_cmd(window, cx));
            }
            ContextMenuAction::Copy => {
                ed.update(cx, |ed, cx| ed.copy_selection_cmd(window, cx));
            }
            ContextMenuAction::Paste => {
                ed.update(cx, |ed, cx| ed.paste_cmd(false, window, cx));
            }
            ContextMenuAction::PastePlain => {
                ed.update(cx, |ed, cx| ed.paste_cmd(true, window, cx));
            }
            ContextMenuAction::DeleteSelection => {
                ed.update(cx, |ed, cx| {
                    ed.delete_selection_cmd(snap.raw_block_preview, window, cx);
                });
            }
            ContextMenuAction::CopyAsMarkdown => {
                ed.update(cx, |ed, cx| {
                    ed.copy_as_mode_cmd(TableCopyMode::Markdown, window, cx);
                });
            }
            ContextMenuAction::CopyAsHtml => {
                ed.update(cx, |ed, cx| {
                    ed.copy_as_mode_cmd(TableCopyMode::Html, window, cx);
                });
            }
            ContextMenuAction::CopyWithoutThemeStyling => {
                ed.update(cx, |ed, cx| {
                    ed.copy_without_theme_styling_cmd(window, cx);
                });
            }
            ContextMenuAction::CopyAsPlain => {
                ed.update(cx, |ed, cx| {
                    ed.copy_as_mode_cmd(TableCopyMode::Plain, window, cx);
                });
            }
            ContextMenuAction::CopyLinkAddress(url) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
                self.toast.show("已复制链接地址", cx);
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyEmoji(glyph) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(glyph));
                self.toast.show("已复制 Emoji", cx);
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyImageBitmap => {
                self.copy_context_image_bitmap(snap.image, cx);
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyCodeBlockContent(range) => {
                ed.update(cx, |ed, cx| {
                    ed.copy_code_block_content_cmd(range, window, cx);
                });
            }
            ContextMenuAction::AutoIndentCodeBlock {
                block_start,
                selected_only,
            } => {
                ed.update(cx, |ed, cx| {
                    ed.auto_indent_code_block_cmd(block_start, selected_only, window, cx);
                });
            }
            ContextMenuAction::CopyMathAsImage => {
                if let Some(m) = snap.math {
                    ed.update(cx, |ed, cx| ed.copy_math_as_image_cmd(m, cx));
                }
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyMathToMsWord => {
                if let Some(m) = snap.math {
                    ed.update(cx, |ed, cx| ed.copy_math_as_mathml_cmd(m, true, cx));
                }
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyMathAsMathMl => {
                if let Some(m) = snap.math {
                    ed.update(cx, |ed, cx| ed.copy_math_as_mathml_cmd(m, false, cx));
                }
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyMathAsTex(tex) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(tex));
                self.toast.show("已复制 TeX 代码", cx);
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyDiagramAsImage => {
                if let Some(src) = snap.code_block.and_then(|c| c.diagram_source) {
                    let dark = cx.theme().dark;
                    ed.update(cx, |ed, cx| ed.copy_diagram_as_image_cmd(src, dark, cx));
                }
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyDiagramAsHtml => {
                if let Some(src) = snap.code_block.and_then(|c| c.diagram_source) {
                    let dark = cx.theme().dark;
                    ed.update(cx, |ed, cx| ed.copy_diagram_as_html_cmd(src, dark, cx));
                }
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::SaveMediaAs(kind) => {
                self.save_context_media_as(kind, snap, window, cx);
            }
            ContextMenuAction::RevealLocalImage(path) => {
                if let Err(err) = pumice_storage::reveal_in_explorer(&path) {
                    self.note(format!("无法打开图片位置：{err:#}"), cx);
                }
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::OpenRemoteImageInBrowser(url) => {
                cx.open_url(&url);
                ed.read(cx).focus_view(window);
            }
            ContextMenuAction::CopyImageToConfiguredDir(dir) => {
                if let Some(img) = snap.image {
                    self.copy_context_image_to_dir(img, dir, window, cx);
                }
            }
            ContextMenuAction::CopyImageToPickedDir => {
                if let Some(img) = snap.image {
                    self.pick_dir_and_copy_context_image(img, window, cx);
                }
            }
            ContextMenuAction::MoveImageToConfiguredDir(dir) => {
                if let Some(img) = snap.image {
                    self.move_context_image_to_dir(img, dir, window, cx);
                }
            }
            ContextMenuAction::RenameOrMoveImage => {
                if let Some(img) = snap.image {
                    self.rename_or_move_context_image_dialog(img, window, cx);
                }
            }
            ContextMenuAction::ZoomImage { range, percent } => {
                ed.update(cx, |ed, cx| {
                    ed.zoom_image_cmd(range, percent, window, cx);
                });
            }
            ContextMenuAction::SwitchImageSyntax { range, to_html } => {
                ed.update(cx, |ed, cx| {
                    ed.switch_image_syntax_cmd(range, to_html, window, cx);
                });
            }
            ContextMenuAction::DeleteLocalImageFile { range, path } => {
                match pumice_storage::trash_entry(&path) {
                    Ok(()) => {
                        ed.update(cx, |ed, cx| {
                            ed.delete_image_syntax_cmd(range, window, cx);
                        });
                        self.toast.show("已将图片移入回收站", cx);
                    }
                    Err(err) => {
                        self.note(format!("删除图片文件失败：{err:#}"), cx);
                    }
                }
            }
            ContextMenuAction::DeleteImageSyntax(range) => {
                ed.update(cx, |ed, cx| {
                    ed.delete_image_syntax_cmd(range, window, cx);
                });
            }
            ContextMenuAction::OpenLink(target) => {
                ed.update(cx, |ed, cx| {
                    ed.open_context_link_cmd(&target, window, cx);
                });
            }
            ContextMenuAction::EditRawBlock(kind) => {
                ed.update(cx, |ed, cx| {
                    ed.enter_raw_block_edit_cmd(kind, window, cx);
                });
            }
            ContextMenuAction::Format(cmd) => {
                ed.update(cx, |ed, cx| {
                    ed.apply_toolbar_format(cmd, window, cx);
                });
            }
            ContextMenuAction::InsertImageDialog => {
                self.import_picture(window, cx);
            }
            ContextMenuAction::InsertTableModal => {
                self.open_table_modal(window, cx);
            }
            ContextMenuAction::InsertFrontMatter => {
                ed.update(cx, |ed, cx| {
                    ed.insert_front_matter(window, cx);
                });
            }
            ContextMenuAction::DeleteBlock(range) => {
                ed.update(cx, |ed, cx| {
                    ed.delete_block_at_cmd(range, window, cx);
                });
            }
            ContextMenuAction::Table {
                range,
                cell,
                action,
            } => {
                ed.update(cx, |ed, cx| {
                    ed.run_table_context_action(range, cell, action, window, cx);
                });
            }
        }
    }

    fn copy_context_image_bitmap(
        &mut self,
        image: Option<crate::features::editor::ContextImage>,
        cx: &mut Context<Self>,
    ) {
        let Some(img) = image else {
            return;
        };
        if !img.can_copy_bitmap() {
            return;
        }
        let bg = cx.background_executor().clone();
        cx.spawn(async move |weak, cx| {
            let res: anyhow::Result<()> = bg
                .spawn(async move {
                    let bytes = read_context_image_bytes(img)?;
                    crate::ui::clipboard::write_image_from_bytes(&bytes)
                })
                .await;
            _ = weak.update(cx, |this, cx| match res {
                Ok(()) => this.toast.show("已拷贝图片到剪贴板", cx),
                Err(err) => this.note(format!("拷贝图片失败：{err:#}"), cx),
            });
        })
        .detach();
    }

    fn copy_context_image_to_dir(
        &mut self,
        img: crate::features::editor::ContextImage,
        target_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let tab_id = tab.id;
        let doc_path = tab.doc.path.clone();
        let editor = tab.editor.clone();
        let doc_source = editor.read(cx).editor.doc.snapshot().to_string();
        let settings = self.session.settings.images.clone();
        let range = img.range.clone();
        match img.resolved {
            Some(pumice_storage::ResolvedPicture::Local(src)) => {
                match pumice_storage::copy_image_typora(
                    &src,
                    &target_dir,
                    doc_path.as_deref(),
                    &doc_source,
                    &settings,
                ) {
                    Ok((_, new_ref)) => {
                        editor.update(cx, |ed, cx| {
                            ed.replace_single_image_src(range, &new_ref, window, cx);
                        });
                        self.toast.show("已复制图片并更新链接", cx);
                    }
                    Err(err) => self.note(format!("复制图片失败：{err:#}"), cx),
                }
            }
            Some(pumice_storage::ResolvedPicture::Remote(url)) => {
                let binding = doc_path.clone();
                let generation = editor.read(cx).editor.generation;
                let revision = editor.read(cx).editor.doc.revision();
                let bg = cx.background_executor().clone();
                cx.spawn_in(window, async move |weak, cx| {
                    let res = bg
                        .spawn(async move {
                            let fetched = super::http::fetch_remote_image(&url)?;
                            let name = remote_file_name(&url, fetched.extension);
                            pumice_storage::save_bytes_image_typora(
                                &fetched.bytes,
                                &name,
                                &target_dir,
                                doc_path.as_deref(),
                                &doc_source,
                                &settings,
                            )
                        })
                        .await;
                    _ = weak.update_in(cx, |this, window, cx| match res {
                        Ok((_, new_ref)) => {
                            let Some(tab) = this.tab_by_id(tab_id) else { return };
                            let ed = tab.editor.read(cx);
                            if ed.editor.generation == generation
                                && ed.editor.doc.revision() == revision
                                && tab.doc.path == binding
                            {
                                tab.editor.update(cx, |ed, cx| {
                                    ed.replace_single_image_src(range, &new_ref, window, cx);
                                });
                            }
                            this.toast.show("已下载并复制图片", cx);
                        }
                        Err(err) => this.note(format!("下载图片失败：{err:#}"), cx),
                    });
                })
                .detach();
            }
            _ => {}
        }
    }

    fn pick_dir_and_copy_context_image(
        &mut self,
        img: crate::features::editor::ContextImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal {
            return;
        }
        self.session.modal = true;
        let parent = crate::ui::file_dialog::parent_hwnd(window);
        let init_dir = self
            .active_tab()
            .and_then(|tab| tab.doc.path.as_deref())
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf));
        let opts = crate::ui::file_dialog::PickFolderOptions {
            title: Some("选择图片目标文件夹".to_owned()),
            directory: init_dir,
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = crate::ui::file_dialog::pick_folder(parent, opts);
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                match picked {
                    Ok(Some(dir)) => this.copy_context_image_to_dir(img, dir, window, cx),
                    Ok(None) => {}
                    Err(err) => this.note(format!("无法打开文件夹选择框：{err:#}"), cx),
                }
            });
        })
        .detach();
    }

    fn move_context_image_to_dir(
        &mut self,
        img: crate::features::editor::ContextImage,
        target_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(src) = img.local_path().cloned() else {
            return;
        };
        let Some(file_name) = src.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let dest = target_dir.join(file_name);
        let Some(tab) = self.active_tab() else {
            return;
        };
        let doc_path = tab.doc.path.clone();
        let editor = tab.editor.clone();
        let doc_source = editor.read(cx).editor.doc.snapshot().to_string();
        let settings = self.session.settings.images.clone();
        match pumice_storage::move_or_rename_image_to_path(
            &src,
            &dest,
            doc_path.as_deref(),
            &doc_source,
            &settings,
        ) {
            Ok((_, new_ref)) => {
                editor.update(cx, |ed, cx| {
                    ed.replace_single_image_src(img.range, &new_ref, window, cx);
                });
                self.toast.show("已移动图片并更新链接", cx);
            }
            Err(err) => self.note(format!("移动图片失败：{err:#}"), cx),
        }
    }

    fn rename_or_move_context_image_dialog(
        &mut self,
        img: crate::features::editor::ContextImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal {
            return;
        }
        let Some(src) = img.local_path().cloned() else {
            return;
        };
        self.session.modal = true;
        let parent = crate::ui::file_dialog::parent_hwnd(window);
        let dir = src.parent().map(std::path::Path::to_path_buf);
        let file_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned);
        let default_ext = src
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_owned);
        let opts = crate::ui::file_dialog::SaveFileOptions {
            title: Some("重命名 / 移动图片到…".to_owned()),
            filters: vec![
                crate::ui::file_dialog::FileFilter::new(
                    "图片文件",
                    &["png", "jpg", "jpeg", "webp", "gif", "bmp", "svg"],
                ),
                crate::ui::file_dialog::FileFilter::new("所有文件", &["*"]),
            ],
            directory: dir,
            file_name,
            default_extension: default_ext,
        };
        let doc_path = self.active_tab().and_then(|tab| tab.doc.path.clone());
        let doc_source = self
            .active_editor()
            .map(|ed| ed.read(cx).editor.doc.snapshot().to_string())
            .unwrap_or_default();
        let settings = self.session.settings.images.clone();
        let range = img.range.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let picked = crate::ui::file_dialog::save_file(parent, opts);
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                match picked {
                    Ok(Some(dest)) => {
                        match pumice_storage::move_or_rename_image_to_path(
                            &src,
                            &dest,
                            doc_path.as_deref(),
                            &doc_source,
                            &settings,
                        ) {
                            Ok((_, new_ref)) => {
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| {
                                        ed.replace_single_image_src(range, &new_ref, window, cx);
                                    });
                                }
                                this.toast.show("已重命名 / 移动图片", cx);
                            }
                            Err(err) => this.note(format!("重命名 / 移动图片失败：{err:#}"), cx),
                        }
                    }
                    Ok(None) => {}
                    Err(err) => this.note(format!("无法打开保存对话框：{err:#}"), cx),
                }
            });
        })
        .detach();
    }

    fn save_context_media_as(
        &mut self,
        kind: SaveMediaKind,
        snap: EditorContextSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal {
            return;
        }
        self.session.modal = true;
        let parent = crate::ui::file_dialog::parent_hwnd(window);
        let init_dir = self
            .active_tab()
            .and_then(|tab| tab.doc.path.as_deref())
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf));
        let (title, default_name, default_ext, filters) = match kind {
            SaveMediaKind::Image => {
                let name = snap
                    .image
                    .as_ref()
                    .and_then(|img| match &img.resolved {
                        Some(pumice_storage::ResolvedPicture::Local(p)) => p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(str::to_owned),
                        Some(pumice_storage::ResolvedPicture::Remote(u)) => {
                            Some(remote_file_name(u, "png"))
                        }
                        _ => pumice_storage::data_uri_mime(&img.raw_target)
                            .and_then(|mime| {
                                super::http::extension_from_mime(&mime.to_ascii_lowercase())
                            })
                            .map(|ext| format!("image.{ext}")),
                    })
                    .unwrap_or_else(|| "image.png".to_owned());
                let ext = std::path::Path::new(&name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("png")
                    .to_owned();
                (
                    "将图像另存为…",
                    name,
                    ext,
                    vec![
                        crate::ui::file_dialog::FileFilter::new(
                            "图片文件",
                            &[
                                "png", "jpg", "jpeg", "webp", "gif", "bmp", "svg", "tif", "tiff",
                                "ico",
                            ],
                        ),
                        crate::ui::file_dialog::FileFilter::new("所有文件", &["*"]),
                    ],
                )
            }
            SaveMediaKind::Diagram => (
                "将图表另存为…",
                "diagram.png".to_owned(),
                "png".to_owned(),
                vec![
                    crate::ui::file_dialog::FileFilter::new("PNG 图像", &["png"]),
                    crate::ui::file_dialog::FileFilter::new("SVG 矢量图", &["svg"]),
                ],
            ),
            SaveMediaKind::Math => (
                "将公式另存为…",
                "formula.png".to_owned(),
                "png".to_owned(),
                vec![
                    crate::ui::file_dialog::FileFilter::new("PNG 图像", &["png"]),
                    crate::ui::file_dialog::FileFilter::new("SVG 矢量图", &["svg"]),
                ],
            ),
        };
        let opts = crate::ui::file_dialog::SaveFileOptions {
            title: Some(title.to_owned()),
            filters,
            directory: init_dir,
            file_name: Some(default_name),
            default_extension: Some(default_ext),
        };
        let dark = cx.theme().dark;
        cx.spawn_in(window, async move |weak, cx| {
            let picked = crate::ui::file_dialog::save_file(parent, opts);
            _ = weak.update_in(cx, |this, _, cx| {
                this.session.modal = false;
                let dest = match picked {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(err) => {
                        this.note(format!("无法打开另存为对话框：{err:#}"), cx);
                        return;
                    }
                };
                let as_svg = dest
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
                match kind {
                    SaveMediaKind::Image => {
                        let Some(img) = snap.image.filter(|img| img.can_copy_bitmap()) else {
                            return;
                        };
                        let bg = cx.background_executor().clone();
                        cx.spawn(async move |weak, cx| {
                            let res: anyhow::Result<()> = bg
                                .spawn(async move {
                                    let bytes = read_context_image_bytes(img)?;
                                    std::fs::write(&dest, bytes)?;
                                    Ok(())
                                })
                                .await;
                            _ = weak.update(cx, |this, cx| match res {
                                Ok(()) => this.toast.show("已保存图像", cx),
                                Err(err) => this.note(format!("保存图像失败：{err:#}"), cx),
                            });
                        })
                        .detach();
                    }
                    SaveMediaKind::Math => {
                        let Some(m) = snap.math else {
                            return;
                        };
                        let Some(ed) = this.active_editor() else {
                            return;
                        };
                        let task = ed.read(cx).export_math_bytes(&m, as_svg, cx);
                        cx.spawn(async move |weak, cx| {
                            let res = task.await.and_then(|bytes| {
                                std::fs::write(&dest, bytes).map_err(|e| e.to_string())
                            });
                            _ = weak.update(cx, |this, cx| match res {
                                Ok(()) => this.toast.show("已保存公式", cx),
                                Err(err) => this.note(format!("保存公式失败：{err}"), cx),
                            });
                        })
                        .detach();
                    }
                    SaveMediaKind::Diagram => {
                        let Some(src) = snap.code_block.and_then(|c| c.diagram_source) else {
                            return;
                        };
                        let Some(ed) = this.active_editor() else {
                            return;
                        };
                        let task = ed.read(cx).export_diagram_bytes(src, dark, as_svg, cx);
                        cx.spawn(async move |weak, cx| {
                            let res = task.await.and_then(|bytes| {
                                std::fs::write(&dest, bytes).map_err(|e| e.to_string())
                            });
                            _ = weak.update(cx, |this, cx| match res {
                                Ok(()) => this.toast.show("已保存图表", cx),
                                Err(err) => this.note(format!("保存图表失败：{err}"), cx),
                            });
                        })
                        .detach();
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::editor::context::{
        ContextBlockKind, ContextCodeBlock, ContextEmoji, ContextImage, ContextLink, ContextMath,
        ContextTable,
    };
    use pumice_core::MathKind;
    use pumice_storage::ResolvedPicture;

    fn default_shortcuts() -> ResolvedShortcuts {
        ResolvedShortcuts::default()
    }

    fn assert_clean_dividers(rows: &[ContextMenuRow]) {
        assert!(!matches!(rows.first(), Some(ContextMenuRow::Divider)), "菜单顶部不应有分隔线");
        assert!(!matches!(rows.last(), Some(ContextMenuRow::Divider)), "菜单底部不应有分隔线");
        for pair in rows.windows(2) {
            assert!(
                !(matches!(pair[0], ContextMenuRow::Divider)
                    && matches!(pair[1], ContextMenuRow::Divider)),
                "菜单不应出现连续双分隔线"
            );
        }
    }

    fn find_submenu<'a>(model: &'a ContextMenuModel, id: SubmenuId) -> Option<&'a SubmenuRow> {
        model.rows.iter().find_map(|r| match r {
            ContextMenuRow::Submenu(s) if s.id == id => Some(s),
            _ => None,
        })
    }

    #[test]
    fn source_mode_menu_has_only_cut_copy_paste_and_respects_readonly() {
        let mut snap = EditorContextSnapshot::default();
        snap.source_mode = true;
        snap.has_selection = false;
        snap.line_wise_copy_cut = false;
        let model = ContextMenuModel::build(&snap, &default_shortcuts());
        assert_eq!(model.rows.len(), 3);
        // line_wise_copy_cut=false 且无选区时剪切与复制均禁用，粘贴启用。
        assert!(matches!(&model.rows[0], ContextMenuRow::Item(i) if i.label == "剪切" && i.disabled));
        assert!(matches!(&model.rows[1], ContextMenuRow::Item(i) if i.label == "复制" && i.disabled));
        assert!(matches!(&model.rows[2], ContextMenuRow::Item(i) if i.label == "粘贴" && !i.disabled));

        snap.readonly = true;
        snap.has_selection = true;
        let ro_model = ContextMenuModel::build(&snap, &default_shortcuts());
        assert_eq!(ro_model.rows.len(), 1);
        assert!(matches!(&ro_model.rows[0], ContextMenuRow::Item(i) if i.label == "复制" && !i.disabled));
    }

    #[test]
    fn readonly_preview_hides_all_write_actions_and_cleans_dividers() {
        let mut snap = EditorContextSnapshot::default();
        snap.readonly = true;
        snap.has_selection = true;
        snap.link = Some(ContextLink {
            range: 0..10,
            target: "https://example.com".into(),
        });
        snap.table = Some(ContextTable {
            range: 0..20,
            row: 1,
            col: 0,
            row_count: 3,
            col_count: 2,
        });
        let model = ContextMenuModel::build(&snap, &default_shortcuts());
        assert_clean_dividers(&model.rows);
        assert!(model.rows.iter().all(|r| !matches!(r, ContextMenuRow::CompactStrip(_))));
        assert!(find_submenu(&model, SubmenuId::BlockStyle).is_none());
        assert!(find_submenu(&model, SubmenuId::Insert).is_none());
        let tbl_sub = find_submenu(&model, SubmenuId::Table).unwrap();
        assert_eq!(tbl_sub.entries.len(), 1);
        assert!(matches!(&tbl_sub.entries[0], SubmenuEntry::Item(i) if i.label == "复制表格"));
        let cp_sub = find_submenu(&model, SubmenuId::CopyPasteAs).unwrap();
        assert!(
            !cp_sub
                .entries
                .iter()
                .any(|e| matches!(e, SubmenuEntry::Item(i) if i.label.contains("粘贴")))
        );
    }

    #[test]
    fn local_and_remote_images_expose_complete_image_menu_and_submenus() {
        let mut snap = EditorContextSnapshot::default();
        snap.doc_saved = true;
        snap.configured_image_dir = Some((PathBuf::from(r"C:\notes\assets"), "assets".into()));
        snap.image = Some(ContextImage {
            range: 0..20,
            raw_target: "./raw/a.png".into(),
            alt: "a".into(),
            is_html: false,
            zoom_percent: None,
            resolved: Some(ResolvedPicture::Local(PathBuf::from(r"C:\notes\raw\a.png"))),
            local_exists: true,
        });
        snap.save_media = Some(SaveMediaKind::Image);
        let model = ContextMenuModel::build(&snap, &default_shortcuts());
        assert_clean_dividers(&model.rows);
        assert!(model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "打开图片位置…")));
        assert!(model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "复制到 assets")));
        assert!(model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "移动到 assets")));
        assert!(model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "删除图片文件" && i.danger)));
        assert!(model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "拷贝图片")));
        assert!(model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "将图像另存为…")));
        assert!(find_submenu(&model, SubmenuId::ZoomImage).is_some());
        assert!(find_submenu(&model, SubmenuId::SwitchImageSyntax).is_some());

        // 远程图片菜单
        snap.image = Some(ContextImage {
            range: 0..30,
            raw_target: "https://cdn.example.com/a.png".into(),
            alt: "a".into(),
            is_html: true,
            zoom_percent: Some(50),
            resolved: Some(ResolvedPicture::Remote("https://cdn.example.com/a.png".into())),
            local_exists: false,
        });
        let remote_model = ContextMenuModel::build(&snap, &default_shortcuts());
        assert_clean_dividers(&remote_model.rows);
        assert!(remote_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "在浏览器中打开图片…")));
        assert!(remote_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "删除图片" && i.danger)));
        let zoom_sub = find_submenu(&remote_model, SubmenuId::ZoomImage).unwrap();
        assert!(zoom_sub.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "50%" && i.checked == Some(true))));
    }

    #[test]
    fn embedded_image_menu_can_use_the_original_without_a_preview() {
        let image = ContextImage {
            range: 0..20,
            raw_target: "data:image/png;base64,AP8=".into(),
            alt: "".into(),
            is_html: false,
            zoom_percent: None,
            resolved: None,
            local_exists: false,
        };
        let snap = EditorContextSnapshot {
            image: Some(image.clone()),
            save_media: Some(SaveMediaKind::Image),
            ..Default::default()
        };
        let model = ContextMenuModel::build(&snap, &default_shortcuts());
        assert!(model.rows.iter().any(|row| matches!(row,
            ContextMenuRow::Item(item) if item.id == "save-media-as" && !item.disabled
        )));
        assert_eq!(read_context_image_bytes(image).unwrap(), [0, 255]);
    }

    #[test]
    fn math_diagram_html_code_and_emoji_contexts_generate_expected_entries() {
        // 1. 折叠态公式块
        let mut math_snap = EditorContextSnapshot::default();
        math_snap.block_kind = ContextBlockKind::MathBlock;
        math_snap.inline_allowed = false;
        math_snap.block_wrap_allowed = false;
        math_snap.paragraph_style_allowed = false;
        math_snap.raw_block_preview = Some(ContextRawBlockKind::Math(0));
        math_snap.math = Some(ContextMath {
            range: 0..10,
            content: 3..7,
            tex: "x^2".into(),
            kind: MathKind::Display,
            is_preview_collapsed: true,
        });
        math_snap.save_media = Some(SaveMediaKind::Math);
        let math_model = ContextMenuModel::build(&math_snap, &default_shortcuts());
        assert_clean_dividers(&math_model.rows);
        assert!(math_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "编辑")));
        assert!(math_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "复制")));
        assert!(math_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "将公式另存为…")));
        assert!(math_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "删除公式块" && i.danger)));
        let math_cp = find_submenu(&math_model, SubmenuId::CopyPasteAs).unwrap();
        assert_eq!(math_cp.entries.len(), 4);

        // 2. 代码块（含图表）+ Emoji
        let mut code_snap = EditorContextSnapshot::default();
        code_snap.block_kind = ContextBlockKind::DiagramBlock;
        code_snap.inline_allowed = false;
        code_snap.code_block = Some(ContextCodeBlock {
            range: 0..30,
            content: 10..26,
            language: Some("mermaid".into()),
            is_diagram: true,
            is_editing_source: true,
            has_selection_in_code: false,
            diagram_source: Some("graph TD; A-->B".into()),
        });
        code_snap.save_media = Some(SaveMediaKind::Diagram);
        let code_model = ContextMenuModel::build(&code_snap, &default_shortcuts());
        assert_clean_dividers(&code_model.rows);
        assert!(code_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "复制代码块内容")));
        assert!(code_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "为选中内容调整缩进" && i.disabled)));
        assert!(code_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "将图表另存为…")));
        let diag_cp = find_submenu(&code_model, SubmenuId::CopyPasteAs).unwrap();
        assert!(diag_cp.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "复制为图片")));

        // 3. Emoji + 引用列表缩进
        let mut prose_snap = EditorContextSnapshot::default();
        prose_snap.in_quote = true;
        prose_snap.emoji = Some(ContextEmoji {
            range: 0..7,
            glyph: "😄".into(),
        });
        let prose_model = ContextMenuModel::build(&prose_snap, &default_shortcuts());
        assert_clean_dividers(&prose_model.rows);
        assert!(prose_model.rows.iter().any(|r| matches!(r, ContextMenuRow::Item(i) if i.label == "复制 '😄'")));
        assert!(prose_model.rows.iter().any(|r| matches!(r, ContextMenuRow::CompactStrip(b) if b.len() == 2)));
    }

    #[test]
    fn table_header_disables_row_moves_and_hides_delete_row() {
        let mut snap = EditorContextSnapshot::default();
        snap.block_kind = ContextBlockKind::Table;
        snap.paragraph_style_allowed = false;
        snap.table = Some(ContextTable {
            range: 0..30,
            row: 0,
            col: 0,
            row_count: 3,
            col_count: 1,
        });
        let model = ContextMenuModel::build(&snap, &default_shortcuts());
        let tbl = find_submenu(&model, SubmenuId::Table).unwrap();
        assert!(tbl.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "上移该行" && i.disabled)));
        assert!(tbl.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "下移该行" && i.disabled)));
        assert!(tbl.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "左移该列" && i.disabled)));
        assert!(tbl.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "右移该列" && i.disabled)));
        assert!(!tbl.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "删除行")));
        assert!(!tbl.entries.iter().any(|e| matches!(e, SubmenuEntry::Item(i) if i.label == "删除列")));
    }

    #[test]
    fn keyboard_nav_maps_compact_strips_and_handles_submenu_and_escape() {
        let mut snap = EditorContextSnapshot::default();
        snap.has_selection = true;
        snap.in_quote = true;
        let model = ContextMenuModel::build(&snap, &default_shortcuts());
        let mut nav = ContextMenuNav::default();

        // 向下落到首行紧凑条（4 格：剪切/复制/粘贴/删除）
        nav.move_vertical(&model, 1);
        assert_eq!(nav.focus_row, Some(0));
        assert_eq!(nav.focus_col, 0);

        // 向右移动 2 格到「粘贴」
        nav.move_horizontal(&model, 1);
        nav.move_horizontal(&model, 1);
        assert_eq!(nav.focus_col, 2);

        // 向下落到「复制／粘贴为…」子菜单并按右箭头展开
        nav.move_vertical(&model, 1);
        assert!(matches!(model.rows[nav.focus_row.unwrap()], ContextMenuRow::Submenu(_)));
        nav.move_horizontal(&model, 1);
        assert!(nav.open_submenu.is_some());
        assert_eq!(nav.submenu_focus, Some(0));

        // 第一次 Esc 仅收起子菜单，第二次 Esc 返回 false 交由外层关闭主菜单
        assert!(nav.escape());
        assert!(nav.open_submenu.is_none());
        assert!(!nav.escape());

        // 视口边界钳位与子菜单左翻验证
        let vp = Size::new(px(500.), px(400.));
        let main_origin = compute_menu_origin(point(px(450.), px(380.)), 224.0, 200.0, vp);
        assert!(f32::from(main_origin.x) + 224.0 <= 500.0);
        assert!(f32::from(main_origin.y) + 200.0 <= 400.0);

        let sub_origin = compute_submenu_origin(main_origin, 224.0, 20.0, 220.0, 180.0, vp);
        assert!(f32::from(sub_origin.x) < f32::from(main_origin.x), "右侧放不下时子菜单应向左翻转");
        assert_eq!(f32::from(sub_origin.x), f32::from(main_origin.x) - 220.0 - SUBMENU_GAP);

        let left_main = point(px(16.), px(40.));
        let sub_right = compute_submenu_origin(left_main, 224.0, 20.0, 220.0, 180.0, vp);
        assert_eq!(f32::from(sub_right.x), f32::from(left_main.x) + 224.0 + SUBMENU_GAP);
    }

    #[test]
    fn submenu_top_offset_uses_measured_row_bounds_and_fallback() {
        let main = Bounds::new(point(px(100.), px(80.)), Size::new(px(224.), px(300.)));
        let row = Bounds::new(point(px(106.), px(190.)), Size::new(px(212.), px(28.)));
        // 实测行相对顶部 110px，扣除 MENU_PAD(5) + border(1) = 6px 后首项水平齐平于 184px。
        assert_eq!(submenu_top_offset(main, row, 80.0, 120.0, 40.0, 720.0), 184.0);
        // 底部空间不足时夹紧至视口底部边距。
        assert_eq!(submenu_top_offset(main, row, 80.0, 600.0, 40.0, 720.0), 112.0);
        // 首帧未测量时回退估算 row_y。
        assert_eq!(
            submenu_top_offset(Bounds::default(), row, 80.0, 120.0, 40.0, 720.0),
            114.0
        );
    }
}
