//! 编辑区右键命中定位与上下文快照构建（对标 Typora 1.14.9 右键菜单矩阵）。

use std::{ops::Range, path::PathBuf};

use gpui::*;
use pumice_core::{
    AlertKind, BlockKind, Markdown, MathKind, Selection, Style as MarkdownStyle, Table,
    parse_image_parts, parse_prefix, span_contains_caret,
};
use pumice_storage::{ResolvedPicture, resolve_picture_source};

use super::{
    EditorEvent, EditorView, ToolbarListKind,
    geometry::hit,
    state::{SYNC_PARSE_LIMIT, code_block_copy_range},
};
use crate::features::table;

/// 由图片、表格单元格、公式卡、图表卡、HTML 卡等直接透传的精确右键命中目标。
#[derive(Clone, Debug)]
pub enum ExplicitRightClickTarget {
    Picture(usize),
    TableCell {
        table_range: Range<usize>,
        cell: table::Cell,
        picture_start: Option<usize>,
    },
    MathBlock(usize),
    DiagramBlock(usize),
    HtmlBlock(usize),
}

/// 右键菜单所需的当前块语义种类（用于「段落 / <块名>」与「删除 <块名>」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextBlockKind {
    Paragraph,
    Heading(u8),
    Quote,
    Alert(AlertKind),
    CodeBlock,
    DiagramBlock,
    MathBlock,
    HtmlBlock,
    Table,
    Rule,
    FrontMatter,
    Toc,
    FootnoteDef,
    LinkDef,
}

impl ContextBlockKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Paragraph => "段落",
            Self::Heading(1) => "一级标题",
            Self::Heading(2) => "二级标题",
            Self::Heading(3) => "三级标题",
            Self::Heading(4) => "四级标题",
            Self::Heading(5) => "五级标题",
            Self::Heading(_) => "六级标题",
            Self::Quote => "引用",
            Self::Alert(AlertKind::Note) => "提醒内容",
            Self::Alert(AlertKind::Tip) => "建议内容",
            Self::Alert(AlertKind::Important) => "重要内容",
            Self::Alert(AlertKind::Warning) => "警告内容",
            Self::Alert(AlertKind::Caution) => "注意内容",
            Self::CodeBlock => "代码块",
            Self::DiagramBlock => "图表",
            Self::MathBlock => "公式块",
            Self::HtmlBlock => "HTML 块",
            Self::Table => "表格",
            Self::Rule => "水平分割线",
            Self::FrontMatter => "YAML Front Matter",
            Self::Toc => "内容目录",
            Self::FootnoteDef => "脚注",
            Self::LinkDef => "链接引用",
        }
    }

    /// 非普通段落且非标题块时显示「删除 <块名>」。
    pub const fn is_deletable_block(self) -> bool {
        !matches!(self, Self::Paragraph | Self::Heading(_))
    }
}

/// 命中图片上下文信息。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ContextImage {
    pub range: Range<usize>,
    pub raw_target: String,
    pub alt: String,
    pub is_html: bool,
    pub zoom_percent: Option<u16>,
    pub resolved: Option<ResolvedPicture>,
    pub local_exists: bool,
}

#[allow(dead_code)]
impl ContextImage {
    pub fn local_path(&self) -> Option<&PathBuf> {
        match &self.resolved {
            Some(ResolvedPicture::Local(p)) => Some(p),
            _ => None,
        }
    }

    pub fn remote_url(&self) -> Option<&str> {
        match &self.resolved {
            Some(ResolvedPicture::Remote(u)) => Some(u.as_str()),
            _ => None,
        }
    }

    pub fn is_local(&self) -> bool {
        self.local_path().is_some()
    }

    pub fn is_remote(&self) -> bool {
        self.remote_url().is_some()
    }

    pub fn can_copy_bitmap(&self) -> bool {
        match &self.resolved {
            Some(ResolvedPicture::Local(_)) => self.local_exists,
            Some(ResolvedPicture::Remote(_)) | Some(ResolvedPicture::DataUri { .. }) => true,
            None => pumice_storage::data_uri_mime(&self.raw_target).is_some(),
        }
    }
}

/// 命中超链接上下文信息。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ContextLink {
    pub range: Range<usize>,
    pub target: String,
}

/// 命中 Emoji 上下文信息。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ContextEmoji {
    pub range: Range<usize>,
    pub glyph: String,
}

/// 命中代码块（含图表源码编辑态）上下文信息。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ContextCodeBlock {
    pub range: Range<usize>,
    pub content: Range<usize>,
    pub language: Option<String>,
    pub is_diagram: bool,
    pub is_editing_source: bool,
    pub has_selection_in_code: bool,
    pub diagram_source: Option<String>,
}

/// 命中公式（行内或块级）上下文信息。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ContextMath {
    pub range: Range<usize>,
    pub content: Range<usize>,
    pub tex: String,
    pub kind: MathKind,
    pub is_preview_collapsed: bool,
}

/// 未展开预览态的原始块类型（用于「编辑」菜单项）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextRawBlockKind {
    Math(usize),
    Diagram(usize),
    Html(usize),
}

/// 命中表格上下文信息。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ContextTable {
    pub range: Range<usize>,
    pub row: usize,
    pub col: usize,
    pub row_count: usize,
    pub col_count: usize,
}

impl ContextTable {
    /// 保护表头行（第 0 行）不可移动，第 1 行不可顶替表头。
    pub const fn can_move_row_up(&self) -> bool {
        self.row > 1
    }

    pub const fn can_move_row_down(&self) -> bool {
        self.row > 0 && self.row + 1 < self.row_count
    }

    pub const fn can_move_col_left(&self) -> bool {
        self.col > 0
    }

    pub const fn can_move_col_right(&self) -> bool {
        self.col + 1 < self.col_count
    }

    /// 仅当存在数据行且当前不在表头行时允许删除行。
    pub const fn can_delete_row(&self) -> bool {
        self.row_count > 1 && self.row > 0
    }

    /// 至少两列时允许删除列。
    pub const fn can_delete_col(&self) -> bool {
        self.col_count >= 2
    }
}

/// 媒体另存为类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMediaKind {
    Image,
    Diagram,
    Math,
}

impl SaveMediaKind {
    pub const fn menu_label(self) -> &'static str {
        match self {
            Self::Image => "将图像另存为…",
            Self::Diagram => "将图表另存为…",
            Self::Math => "将公式另存为…",
        }
    }
}

/// 完整的编辑区右键菜单上下文快照（供 `app/editor_context_menu.rs` 纯函数构表）。
#[derive(Clone, Debug)]
pub struct EditorContextSnapshot {
    pub source_mode: bool,
    pub readonly: bool,
    pub has_selection: bool,
    pub line_wise_copy_cut: bool,
    pub doc_saved: bool,
    /// 当前文档生效的配置图片目标目录 `(绝对路径, 展示名)`（由 `Workspace` 结合 `ImageSettings` 补充）。
    pub configured_image_dir: Option<(PathBuf, String)>,
    pub block_kind: ContextBlockKind,
    pub block_range: Range<usize>,
    pub heading_level: Option<u8>,
    pub in_quote: bool,
    pub in_list: Option<ToolbarListKind>,
    pub in_footnote_or_link_def: bool,
    pub in_front_matter: bool,
    pub inline_bold: bool,
    pub inline_italic: bool,
    pub inline_code: bool,
    pub inline_link: bool,
    pub inline_allowed: bool,
    pub block_wrap_allowed: bool,
    pub paragraph_style_allowed: bool,
    pub headings_allowed: bool,
    pub image: Option<ContextImage>,
    pub link: Option<ContextLink>,
    pub emoji: Option<ContextEmoji>,
    pub code_block: Option<ContextCodeBlock>,
    pub math: Option<ContextMath>,
    pub raw_block_preview: Option<ContextRawBlockKind>,
    pub table: Option<ContextTable>,
    pub save_media: Option<SaveMediaKind>,
}

impl Default for EditorContextSnapshot {
    fn default() -> Self {
        Self {
            source_mode: false,
            readonly: false,
            has_selection: false,
            line_wise_copy_cut: true,
            doc_saved: false,
            configured_image_dir: None,
            block_kind: ContextBlockKind::Paragraph,
            block_range: 0..0,
            heading_level: None,
            in_quote: false,
            in_list: None,
            in_footnote_or_link_def: false,
            in_front_matter: false,
            inline_bold: false,
            inline_italic: false,
            inline_code: false,
            inline_link: false,
            inline_allowed: true,
            block_wrap_allowed: true,
            paragraph_style_allowed: true,
            headings_allowed: true,
            image: None,
            link: None,
            emoji: None,
            code_block: None,
            math: None,
            raw_block_preview: None,
            table: None,
            save_media: None,
        }
    }
}

/// 编辑器上报给 `Workspace` 的打开右键菜单事件负载。
#[derive(Clone, Debug)]
pub struct EditorContextMenuRequest {
    pub position: Point<Pixels>,
    pub snapshot: EditorContextSnapshot,
}

impl EditorView {
    /// 编辑区统一右键入口：先按规则保留选区或切焦到落点，再一次性构建上下文快照并上报 `Workspace`。
    pub(crate) fn handle_editor_right_click(
        &mut self,
        pos: Point<Pixels>,
        explicit: Option<ExplicitRightClickTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_blocked {
            return;
        }
        self.clear_footnote_tip(cx);
        self.dismiss_emoji_suggest(cx);
        self.dismiss_fence_suggest(cx);

        // 1. 选区保留 / 光标与命中元素重定位。
        let mut hit_emoji_range: Option<Range<usize>> = None;
        let probe_offset: usize = match &explicit {
            Some(ExplicitRightClickTarget::Picture(start)) => {
                if !self.readonly {
                    table::grid_leave(self, window, cx);
                    self.picture.select_explicitly(*start);
                    self.editor.selection = Selection::caret((*start).min(self.editor.doc.len()));
                }
                *start
            }
            Some(ExplicitRightClickTarget::TableCell {
                table_range,
                cell,
                picture_start,
            }) => {
                if let Some(pic_start) = picture_start {
                    *pic_start
                } else {
                    self.picture.selected = None;
                    let source = self.editor.doc.slice(table_range.clone());
                    let spans =
                        Table::raw_cell_spans_with(&source, self.markdown_options.inline_math);
                    spans
                        .get(cell.0)
                        .and_then(|r| r.get(cell.1))
                        .map(|rel| table_range.start + rel.start)
                        .unwrap_or(table_range.start)
                }
            }
            Some(ExplicitRightClickTarget::MathBlock(start))
            | Some(ExplicitRightClickTarget::DiagramBlock(start))
            | Some(ExplicitRightClickTarget::HtmlBlock(start)) => {
                if !self.readonly {
                    table::grid_leave(self, window, cx);
                    self.picture.selected = None;
                }
                *start
            }
            None => {
                if !self.editor.source {
                    hit_emoji_range = self
                        .editor
                        .layouts
                        .borrow()
                        .values()
                        .find_map(|layout| layout.emoji_at(pos));
                }
                let hit_offset = hit(&self.editor.layouts.borrow(), pos, true)
                    .map(|o| self.editor.doc.floor_boundary(o.min(self.editor.doc.len())));
                let cur_sel = self.editor.selection.range();
                let keep_sel = !cur_sel.is_empty()
                    && hit_offset.is_some_and(|at| cur_sel.start <= at && at <= cur_sel.end);
                if !keep_sel {
                    if let Some(at) = hit_offset {
                        table::grid_leave(self, window, cx);
                        self.picture.selected = None;
                        self.editor.selection = Selection::caret(at);
                        if !self.readonly {
                            self.normalize_live_caret();
                            self.sync_editing_guard_on_cursor_move(cx);
                        }
                        cx.notify();
                    }
                }
                hit_offset.unwrap_or(self.editor.selection.head)
            }
        };

        let snapshot = self.build_context_snapshot(probe_offset, explicit, hit_emoji_range);
        if !self.readonly {
            // 右键瞬间可能正处于光标闪烁暗期，主动点亮以便菜单接管焦点后仍清晰显示光标位置。
            self.editor.caret_on = true;
            cx.notify();
        }
        cx.emit(EditorEvent::OpenContextMenu(EditorContextMenuRequest {
            position: pos,
            snapshot,
        }));
    }

    fn build_context_snapshot(
        &self,
        probe_offset: usize,
        explicit: Option<ExplicitRightClickTarget>,
        hit_emoji_range: Option<Range<usize>>,
    ) -> EditorContextSnapshot {
        let doc = &self.editor.doc;
        let sel = self.editor.selection.range();
        let has_selection = !sel.is_empty();
        let mut snap = EditorContextSnapshot {
            source_mode: self.editor.source,
            readonly: self.readonly,
            has_selection,
            line_wise_copy_cut: self.editor_settings.line_wise_copy_cut,
            doc_saved: self.doc_path.is_some(),
            ..EditorContextSnapshot::default()
        };

        // 源代码模式仅需 3 项剪贴板菜单，无需解析实时块语义。
        if self.editor.source {
            return snap;
        }

        let full_text = doc.snapshot().to_string();
        let owned_md;
        let md: &Markdown = if self.editor.parsed_generation == self.editor.generation
            && self.editor.parsed_revision == doc.revision()
        {
            &self.editor.parsed
        } else if full_text.len() <= SYNC_PARSE_LIMIT {
            owned_md = Markdown::parse_with(&full_text, self.markdown_options);
            &owned_md
        } else {
            &self.editor.parsed
        };

        let at = probe_offset.min(full_text.len());
        let yaml = md.front_matter_body().map(|body| full_text[body].to_owned());

        // 1. 表格检测
        if let Some(ExplicitRightClickTarget::TableCell {
            ref table_range,
            cell,
            ..
        }) = explicit
        {
            if let Some(tbl) = full_text
                .get(table_range.clone())
                .and_then(|s| Table::parse_with(s, self.markdown_options.inline_math))
            {
                snap.table = Some(ContextTable {
                    range: table_range.clone(),
                    row: cell.0.min(tbl.rows.len().saturating_sub(1)),
                    col: cell.1.min(tbl.alignment.len().saturating_sub(1)),
                    row_count: tbl.rows.len(),
                    col_count: tbl.alignment.len(),
                });
            }
        } else if let Some(tbl_span) = md
            .tables
            .iter()
            .find(|t| span_contains_caret(&full_text, t, at))
            .cloned()
            && let Some(tbl) = full_text
                .get(tbl_span.clone())
                .and_then(|s| Table::parse_with(s, self.markdown_options.inline_math))
        {
            let (row, col) = if let Some(sel) = self.table.selected
                && sel.start == tbl_span.start
            {
                (sel.head.0, sel.head.1)
            } else {
                (0, 0)
            };
            snap.table = Some(ContextTable {
                range: tbl_span,
                row: row.min(tbl.rows.len().saturating_sub(1)),
                col: col.min(tbl.alignment.len().saturating_sub(1)),
                row_count: tbl.rows.len(),
                col_count: tbl.alignment.len(),
            });
        }

        // 2. 图片检测
        let matched_pic = match &explicit {
            Some(ExplicitRightClickTarget::Picture(start))
            | Some(ExplicitRightClickTarget::TableCell {
                picture_start: Some(start),
                ..
            }) => md.pictures.iter().find(|p| p.range.start == *start),
            _ => md
                .pictures
                .iter()
                .find(|p| p.range.start <= at && at < p.range.end),
        };
        if let Some(pic) = matched_pic {
            let raw_src = full_text.get(pic.range.clone()).unwrap_or("");
            let parts = parse_image_parts(raw_src);
            let is_html = parts.as_ref().is_some_and(|p| p.is_html);
            let zoom_percent = parts
                .as_ref()
                .and_then(|p| p.zoom_percent())
                .or_else(|| pic.sizing.zoom.map(|z| (z * 100.0).round() as u16));
            // 菜单只读取 data URI 的类型，显式操作再到后台解码原始字节。
            let resolved = if pumice_storage::data_uri_mime(&pic.target).is_some() {
                None
            } else {
                resolve_picture_source(
                    self.doc_path.as_deref(),
                    yaml.as_deref(),
                    &self.pending_pictures,
                    &pic.target,
                )
            };
            let local_exists = matches!(&resolved, Some(ResolvedPicture::Local(p)) if p.is_file());
            snap.image = Some(ContextImage {
                range: pic.range.clone(),
                raw_target: pic.target.clone(),
                alt: pic.alt.clone(),
                is_html,
                zoom_percent,
                resolved,
                local_exists,
            });
            snap.save_media = Some(SaveMediaKind::Image);
        }

        // 3. 超链接检测（行内链接 / 自动链接 / 引用式链接定义 URL）
        if let Some(link) = md.link_at(at) {
            snap.link = Some(ContextLink {
                range: link.range.clone(),
                target: link.target.clone(),
            });
        } else if let Some(def) = md.link_def_at(at)
            && def.dest.start <= at
            && at <= def.dest.end
        {
            let raw = full_text
                .get(def.dest.clone())
                .unwrap_or("")
                .trim_matches(|c| c == '<' || c == '>')
                .to_owned();
            if !raw.is_empty() && !raw.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
                snap.link = Some(ContextLink {
                    range: def.dest.clone(),
                    target: raw,
                });
            }
        }

        // 4. Emoji 检测
        let matched_emoji = hit_emoji_range
            .as_ref()
            .and_then(|r| md.emojis.iter().find(|e| e.range == *r))
            .or_else(|| {
                md.emojis
                    .iter()
                    .find(|e| e.range.start <= at && at < e.range.end)
            });
        if let Some(em) = matched_emoji {
            snap.emoji = Some(ContextEmoji {
                range: em.range.clone(),
                glyph: em.glyph.to_owned(),
            });
        }

        // 5. 公式检测（显式公式块卡片或行内/块级公式）
        let matched_math = match &explicit {
            Some(ExplicitRightClickTarget::MathBlock(start)) => md
                .math
                .iter()
                .find(|m| m.range.start == *start),
            _ => md
                .math
                .iter()
                .find(|m| span_contains_caret(&full_text, &m.range, at)),
        };
        if let Some(m) = matched_math {
            let tex = full_text
                .get(m.content.clone())
                .unwrap_or("")
                .trim_matches(['\r', '\n'])
                .to_owned();
            let is_collapsed_display = m.kind == MathKind::Display
                && self.math.edit != Some((MathKind::Display, m.range.start));
            if is_collapsed_display {
                snap.raw_block_preview = Some(ContextRawBlockKind::Math(m.range.start));
            }
            snap.math = Some(ContextMath {
                range: m.range.clone(),
                content: m.content.clone(),
                tex,
                kind: m.kind,
                is_preview_collapsed: is_collapsed_display,
            });
            snap.save_media = Some(SaveMediaKind::Math);
        }

        // 6. 代码块 / Mermaid 图表检测
        let matched_code = match &explicit {
            Some(ExplicitRightClickTarget::DiagramBlock(start)) => md
                .code_blocks
                .iter()
                .find(|cb| cb.range.start == *start),
            _ => md
                .code_blocks
                .iter()
                .find(|cb| span_contains_caret(&full_text, &cb.range, at)),
        };
        if let Some(cb) = matched_code {
            // ```math 围栏按公式块处理，不按普通代码块处理。
            if cb.is_math_fence_with(self.markdown_options.code_block_math) {
                if snap.math.is_none() {
                    let tex = full_text
                        .get(cb.content.clone())
                        .unwrap_or("")
                        .trim_matches(['\r', '\n'])
                        .to_owned();
                    let is_collapsed =
                        self.math.edit != Some((MathKind::Display, cb.range.start));
                    if is_collapsed {
                        snap.raw_block_preview = Some(ContextRawBlockKind::Math(cb.range.start));
                    }
                    snap.math = Some(ContextMath {
                        range: cb.range.clone(),
                        content: cb.content.clone(),
                        tex,
                        kind: MathKind::Display,
                        is_preview_collapsed: is_collapsed,
                    });
                    snap.save_media = Some(SaveMediaKind::Math);
                }
            } else {
                let is_diagram = self.is_mermaid_code_block_enabled(cb);
                let is_editing_source = if is_diagram {
                    self.diagram.edit == Some(cb.range.start)
                } else {
                    true
                };
                if is_diagram && !is_editing_source {
                    snap.raw_block_preview = Some(ContextRawBlockKind::Diagram(cb.range.start));
                }
                let copy_range = code_block_copy_range(doc, cb);
                let diagram_source = is_diagram.then(|| doc.slice(copy_range.clone()));
                let has_selection_in_code = !sel.is_empty()
                    && sel.start < cb.range.end
                    && sel.end > cb.range.start;
                snap.code_block = Some(ContextCodeBlock {
                    range: cb.range.clone(),
                    content: copy_range,
                    language: cb.language.clone(),
                    is_diagram,
                    is_editing_source,
                    has_selection_in_code,
                    diagram_source,
                });
                if is_diagram {
                    snap.save_media = Some(SaveMediaKind::Diagram);
                }
            }
        }

        // 7. HTML 块检测
        let matched_html = match &explicit {
            Some(ExplicitRightClickTarget::HtmlBlock(start)) => md
                .html_blocks
                .iter()
                .find(|hb| hb.range.start == *start),
            _ => md
                .html_blocks
                .iter()
                .find(|hb| span_contains_caret(&full_text, &hb.range, at)),
        };
        if let Some(hb) = matched_html {
            if self.html.edit != Some(hb.range.start) {
                snap.raw_block_preview = Some(ContextRawBlockKind::Html(hb.range.start));
            }
            snap.block_kind = ContextBlockKind::HtmlBlock;
            snap.block_range = hb.range.clone();
        }

        // 8. 块语义、列表/引用、Front Matter、TOC、脚注/链接定义与行内激活态
        let line_idx = doc.line_at(at);
        let line_start = doc.line_start(line_idx);
        let line_end = doc.line_end(line_idx);
        let line_text = doc.slice(line_start..line_end);

        let in_fm = md
            .front_matter
            .as_ref()
            .is_some_and(|r| span_contains_caret(&full_text, r, at));
        snap.in_front_matter = in_fm;

        let in_footnote = md
            .footnote_defs
            .iter()
            .find(|d| span_contains_caret(&full_text, &d.range, at));
        let in_link_def = md
            .link_defs
            .iter()
            .find(|d| span_contains_caret(&full_text, &d.range, at));
        snap.in_footnote_or_link_def = in_footnote.is_some() || in_link_def.is_some();

        let is_toc_line = matches!(line_text.trim(), "[TOC]" | "[toc]" | "[Toc]");

        // 计算顶层块范围与种类
        let top_block = md
            .blocks
            .iter()
            .filter(|b| span_contains_caret(&full_text, &b.range, at))
            .max_by_key(|b| b.range.len());

        if let Some(ref tbl) = snap.table {
            snap.block_kind = ContextBlockKind::Table;
            snap.block_range = tbl.range.clone();
        } else if in_fm {
            snap.block_kind = ContextBlockKind::FrontMatter;
            snap.block_range = md.front_matter.clone().unwrap_or(line_start..line_end);
        } else if let Some(ref m) = snap.math
            && m.kind == MathKind::Display
        {
            snap.block_kind = ContextBlockKind::MathBlock;
            snap.block_range = m.range.clone();
        } else if let Some(ref cb) = snap.code_block {
            snap.block_kind = if cb.is_diagram {
                ContextBlockKind::DiagramBlock
            } else {
                ContextBlockKind::CodeBlock
            };
            snap.block_range = cb.range.clone();
        } else if matched_html.is_some() {
            // 已设置 HtmlBlock
        } else if is_toc_line {
            snap.block_kind = ContextBlockKind::Toc;
            snap.block_range = line_start..line_end;
        } else if let Some(def) = in_footnote {
            snap.block_kind = ContextBlockKind::FootnoteDef;
            snap.block_range = def.range.clone();
        } else if let Some(def) = in_link_def {
            snap.block_kind = ContextBlockKind::LinkDef;
            snap.block_range = def.range.clone();
        } else if let Some(h) = md
            .headings
            .iter()
            .find(|h| span_contains_caret(&full_text, &h.range, at))
        {
            snap.block_kind = ContextBlockKind::Heading(h.level);
            snap.heading_level = Some(h.level);
            snap.block_range = h.range.clone();
        } else if let Some(alert) = md
            .alerts
            .iter()
            .find(|a| span_contains_caret(&full_text, &a.quote, at))
        {
            snap.block_kind = ContextBlockKind::Alert(alert.kind);
            snap.block_range = alert.quote.clone();
        } else if let Some(b) = top_block {
            snap.block_range = b.range.clone();
            snap.block_kind = match b.kind {
                BlockKind::Rule => ContextBlockKind::Rule,
                BlockKind::Quote => ContextBlockKind::Quote,
                BlockKind::Heading(lv) => {
                    snap.heading_level = Some(lv);
                    ContextBlockKind::Heading(lv)
                }
                BlockKind::Code => ContextBlockKind::CodeBlock,
                BlockKind::Math => ContextBlockKind::MathBlock,
                BlockKind::Html => ContextBlockKind::HtmlBlock,
                BlockKind::Table => ContextBlockKind::Table,
                BlockKind::FrontMatter => ContextBlockKind::FrontMatter,
                BlockKind::FootnoteDef => ContextBlockKind::FootnoteDef,
                BlockKind::LinkDef => ContextBlockKind::LinkDef,
                BlockKind::Paragraph | BlockKind::List { .. } | BlockKind::ListItem { .. } => {
                    ContextBlockKind::Paragraph
                }
            };
        } else {
            snap.block_range = line_start..line_end;
        }

        // 引用 / 列表激活状态
        let in_literal = matches!(
            snap.block_kind,
            ContextBlockKind::CodeBlock
                | ContextBlockKind::DiagramBlock
                | ContextBlockKind::MathBlock
                | ContextBlockKind::HtmlBlock
                | ContextBlockKind::FrontMatter
                | ContextBlockKind::Rule
        );
        if !in_literal && snap.table.is_none() {
            snap.in_quote = md
                .quotes
                .iter()
                .any(|q| span_contains_caret(&full_text, q, at))
                || line_text.trim_start().starts_with('>');
            if let Some(pre) = parse_prefix(&line_text)
                && !pre.marker.is_empty()
            {
                if pre.ordered {
                    snap.in_list = Some(ToolbarListKind::Ordered);
                } else {
                    let body = &line_text[pre.content..];
                    let is_task = body.starts_with("[ ] ")
                        || body.starts_with("[x] ")
                        || body.starts_with("[X] ")
                        || matches!(body, "[ ]" | "[x]" | "[X]");
                    snap.in_list = Some(if is_task {
                        ToolbarListKind::Task
                    } else {
                        ToolbarListKind::Unordered
                    });
                }
            }
        }

        // 行内样式激活状态
        if !in_literal {
            let sel_end = if sel.is_empty() { at } else { sel.end.min(full_text.len()) };
            let sel_start = if sel.is_empty() { at } else { sel.start.min(full_text.len()) };
            let has_style = |kind: MarkdownStyle| {
                md.inline_spans
                    .iter()
                    .any(|s| s.kind == kind && s.owner.start <= sel_start && sel_end <= s.owner.end)
            };
            snap.inline_bold = has_style(MarkdownStyle::Strong);
            snap.inline_italic = has_style(MarkdownStyle::Emphasis);
            snap.inline_code = has_style(MarkdownStyle::Code);
            snap.inline_link = has_style(MarkdownStyle::Link) || snap.link.is_some();
        }

        // 菜单分段可用性标志
        snap.inline_allowed = !in_literal;
        snap.block_wrap_allowed = !matches!(
            snap.block_kind,
            ContextBlockKind::HtmlBlock
                | ContextBlockKind::MathBlock
                | ContextBlockKind::FrontMatter
        );
        snap.paragraph_style_allowed = !matches!(
            snap.block_kind,
            ContextBlockKind::Table
                | ContextBlockKind::HtmlBlock
                | ContextBlockKind::MathBlock
                | ContextBlockKind::FrontMatter
        );
        snap.headings_allowed = matches!(
            snap.block_kind,
            ContextBlockKind::Paragraph
                | ContextBlockKind::Heading(_)
                | ContextBlockKind::Quote
                | ContextBlockKind::Alert(_)
        );

        snap
    }
}
