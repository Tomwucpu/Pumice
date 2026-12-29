//! 编辑器光标导航、可见行规范化、智能全选、块退出与退格/删除命令。

use gpui::*;
use pumice_core::Selection;

use super::super::{
    EditorView, layout, reveal,
    state::{
        code_block_body_lines, code_block_copy_range, is_hidden_fence_line,
        is_hidden_math_fence_line,
    },
};
use crate::features::table;

impl EditorView {
    pub(in super::super) fn live_content_start(&self, line: usize) -> usize {
        let start = self.editor.doc.line_start(line);
        if self.editor.source {
            return start;
        }
        let Some(syntax) = self.editor.analysis() else {
            return start;
        };
        let end = self.editor.doc.line_end(line);
        let text = self.editor.doc.slice(start..end);
        if self.editor_settings.expand_simple_block
            && let Some(prefix) = syntax.heading_prefix_range(start, &text)
        {
            return prefix.start;
        }
        let mut pos = syntax.live_content_start(start, &text);
        if let Some(code) = syntax
            .code_block_at(start)
            .or_else(|| syntax.code_block_at(end.saturating_sub(1).max(start)))
            .filter(|b| b.fenced && start >= b.content.start && start < b.content.end)
        {
            pos = pos.max(syntax.code_line_content_start(code, start, end));
        }
        if (self.editor.soft_break_line == Some(line)
            || pumice_core::blocks::is_indented_list_blank_line(&text))
            && let Some((_, hide)) = super::super::render::soft_break_list_alignment(
                &self.editor.doc,
                syntax,
                line,
                &text,
                start,
                end,
                None,
            )
        {
            pos = pos.max(hide.end.min(end));
        }
        pos
    }

    pub(in super::super) fn is_live_hidden_line(&self, line: usize) -> bool {
        if self.editor.source {
            return false;
        }
        if self.editor.soft_break_line == Some(line)
            && Self::line_is_soft_break_blank(&self.editor.doc, line)
        {
            return false;
        }
        layout::is_live_hidden_line_with(
            self.editor.analysis(),
            &self.editor.doc,
            line,
            Some(&self.table.source_tables),
            self.markdown_options.inline_math,
        )
    }

    pub(in super::super) fn next_visible_line(&self, mut line: usize, forward: bool) -> Option<usize> {
        let total = self.editor.doc.line_count();
        loop {
            if forward {
                line += 1;
                if line >= total {
                    return None;
                }
            } else {
                line = line.checked_sub(1)?;
            }
            if !self.is_live_hidden_line(line) {
                return Some(line);
            }
        }
    }

    pub(in super::super) fn normalize_live_caret(&mut self) {
        if self.editor.source || self.table.is_active() {
            return;
        }
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        let line = doc.line_at(head);
        if syntax.front_matter_fence(doc.line_start(line))
            && let Some(body) = syntax.front_matter_body()
            && !body.is_empty()
            && self.editor.selection.range().is_empty()
        {
            let next = if line == 0 {
                body.start
            } else {
                doc.line_end(line - 1)
            };
            self.editor.move_to(next, false);
            return;
        }
        // 块级公式的 $$ 定界行在实时预览中隐藏，光标落入时跳至正文首/末。
        let editing_empty_math = self
            .editing_display_math()
            .is_some_and(|formula| formula.content.is_empty());
        let math_fence = syntax
            .math
            .iter()
            .find(|formula| is_hidden_math_fence_line(doc, formula, line))
            .cloned();
        if let Some(block) = syntax.code_block_at(head)
            && block.fenced
            && is_hidden_fence_line(doc, block, line)
        {
            let open_line = doc.line_at(block.open_line.start);
            let next = if line == open_line {
                if !block.content.is_empty() {
                    block.content.start
                } else {
                    block.close_line.as_ref().map_or(head, |c| c.start)
                }
            } else {
                let (_, last) = code_block_body_lines(doc, block);
                doc.line_end(last)
            };
            if self.editor.selection.range().is_empty() {
                self.editor.selection = Selection::caret(next);
            } else {
                self.editor.selection.head = next;
            }
        }

        if let Some(formula) = math_fence
            && !editing_empty_math
        {
            let open_line = doc.line_at(formula.open.start);
            let close_line = doc.line_at(formula.close.start);
            let next = if line == open_line {
                if !formula.content.is_empty() {
                    Some(formula.content.start)
                } else {
                    None
                }
            } else if !formula.content.is_empty() {
                let first = doc.line_at(formula.content.start);
                let last = close_line.saturating_sub(1).max(first);
                Some(doc.line_end(last))
            } else {
                None
            };
            if let Some(next) = next
                && self.editor.selection.range().is_empty()
            {
                self.editor.selection = Selection::caret(next);
            } else if let Some(next) = next {
                self.editor.selection.head = next;
            }
        }

        if self.editor.selection.range().is_empty() {
            let head = self.editor.selection.head;
            let in_rendered_table = self.editor.analysis().is_some_and(|syntax| {
                syntax.tables.iter().any(|t| {
                    t.contains(&head) && !self.table.source_tables.contains(&t.start)
                })
            });
            let cur = self.editor.doc.line_at(head);
            if !editing_empty_math && !in_rendered_table && self.is_live_hidden_line(cur) {
                // 若紧邻上方存在同一空行段内的可见空段（如文末孤立单换行），优先归位到该空段；
                // 否则优先向下归位到下一可见行首，无下文时向上归位到上一可见行尾。
                let target = if cur > 0
                    && self.editor.doc.is_blank_line(cur)
                    && self.editor.doc.is_blank_line(cur - 1)
                    && !self.is_live_hidden_line(cur - 1)
                {
                    Some((cur - 1, false))
                } else if let Some(down) = self.next_visible_line(cur, true) {
                    Some((down, true))
                } else {
                    self.next_visible_line(cur, false).map(|up| (up, false))
                };
                if let Some((target_line, forward)) = target {
                    let next = if forward {
                        self.live_content_start(target_line)
                    } else {
                        self.editor
                            .doc
                            .line_end(target_line)
                            .max(self.live_content_start(target_line))
                    };
                    self.editor.selection = Selection::caret(next);
                    return;
                }
            }
            let min_col = self.live_content_start(cur);
            if self.editor.selection.head < min_col {
                self.editor.selection = Selection::caret(min_col);
            }
        }
    }

    /// 退出块级编辑卡片（Esc 结束公式/图表/HTML 编辑）：优先跳到下方下一可见行，文末则补齐 `\n\n` 可见空段。
    pub(in super::super) fn move_out_after_block_line(
        &mut self,
        block_last_line: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(next_line) = self.next_visible_line(block_last_line, true) {
            let target = self.live_content_start(next_line);
            self.editor.move_to(target, false);
            cx.notify();
            return;
        }
        let nl = self.newline();
        let end = self.editor.doc.len();
        let ends_nl = end > 0
            && self
                .editor
                .doc
                .slice(end.saturating_sub(1)..end)
                .ends_with('\n');
        let insert = if ends_nl {
            nl.to_owned()
        } else {
            format!("{nl}{nl}")
        };
        let caret = end + insert.len();
        self.replace_with_selection(end..end, &insert, Selection::caret(caret), cx);
    }

    pub(in super::super) fn exit_code_block(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        if self.editor.source {
            self.insert(self.newline(), cx);
            return;
        }
        let head = self.editor.selection.head;
        if let Some(formula) = self.math_at(head)
            && formula.kind == pumice_core::MathKind::Display
        {
            self.math.edit = None;
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Math, None);
        } else if self.mermaid_block_at(head).is_some() {
            self.diagram.edit = None;
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Mermaid, None);
        } else if self.html_block_at(head).is_some() {
            self.html.edit = None;
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Html, None);
        }
        // 统一走 `InsertParagraphAfter`（按 `\n\n` 双换行模型在当前顶层块下方新建可见段落块）：
        // 覆盖列表（有序/无序/任务）、引用、标题、段落、代码块、公式块、HTML 块与 Front Matter，
        // 保证新建段落块始终可见且光标正常显示。
        self.apply_format(pumice_core::FormatCmd::InsertParagraphAfter, cx);
    }

    pub(in super::super) fn select_all_smart(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            self.typewriter.focus_scroll_suspended = false;
            if !self.editor.source && table::grid_select_all(self, cx) {
                return;
            }
            self.editor.selection = Selection {
                anchor: 0,
                head: self.editor.doc.len(),
            };
            self.typewriter.preview_focus_range = Some(0..self.editor.doc.len());
            cx.notify();
            return;
        }
        self.editor.reveal_freeze = None;
        self.picture.clear_selection_retention();
        if !self.editor.source && table::grid_select_all(self, cx) {
            return;
        }
        if !self.editor.source
            && let Some(body) = self.editor.parsed.front_matter_body()
            && body.contains(&self.editor.selection.head)
        {
            let last = self.editor.doc.line_at(body.end.saturating_sub(1));
            let end = self.editor.doc.line_end(last);
            if body.start < end && self.editor.selection.range() != (body.start..end) {
                self.editor.selection = Selection {
                    anchor: body.start,
                    head: end,
                };
                cx.notify();
                return;
            }
        }
        if !self.editor.source
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(self.editor.selection.head))
                .filter(|block| block.fenced)
        {
            let body = code_block_copy_range(&self.editor.doc, block);
            if !body.is_empty() && self.editor.selection.range() != body {
                self.editor.selection = Selection {
                    anchor: body.start,
                    head: body.end,
                };
                self.editor.caret_on = true;
                cx.notify();
                return;
            }
        }
        table::clear_grid_selection(self);
        self.editor.selection = Selection {
            anchor: 0,
            head: self.editor.doc.len(),
        };
        cx.notify();
    }

    pub(in super::super) fn navigate(&mut self, kind: &str, select: bool, cx: &mut Context<Self>) {
        if self.readonly {
            if !select {
                let step = self.scale.body_line() * 2.0;
                match kind {
                    "up" => {
                        self.scroll_by_stable(-step);
                        cx.notify();
                    }
                    "down" => {
                        self.scroll_by_stable(step);
                        cx.notify();
                    }
                    _ => {}
                }
            }
            return;
        }
        self.typewriter.focus_scroll_suspended = false;
        self.clear_composition(cx);
        if !select && matches!(kind, "up" | "down") {
            let delta = if kind == "up" { -1 } else { 1 };
            if self.move_emoji_suggest(delta, cx) {
                return;
            }
            if self.move_fence_suggest(delta, cx) {
                return;
            }
        }
        self.editor.cancel_scroll_animations();
        let head = self.editor.selection.head;
        let range = self.editor.selection.range();
        let prev_picture = self.active_picture_start(true);
        // 已展开的图片源码按字素扩选，避免在边界处把可见源码当作折叠图片跳过。
        let extending_picture_source = select
            && prev_picture
                .and_then(|start| reveal::picture_by_start(self.editor.view_syntax()?, start))
                .is_some_and(|pic| match kind {
                    "left" => pic.range.start < head && head <= pic.range.end,
                    "right" => pic.range.contains(&head),
                    _ => false,
                });
        let prev_math_edit = self.math.edit;
        let line = self.editor.doc.line_at(head);
        let start = self.editor.doc.line_start(line);
        let live_min = self.live_content_start(line);
        if !matches!(kind, "up" | "down") {
            self.editor.preferred_x.set(None);
        }
        let math_exit = if !select && !self.editor.source && range.is_empty() {
            self.math_navigation_exit(head, kind)
        } else {
            None
        };
        let mermaid_exit = if math_exit.is_none() && !select && !self.editor.source && range.is_empty() {
            self.mermaid_navigation_exit(head, kind)
        } else {
            None
        };
        let html_exit = if math_exit.is_none()
            && mermaid_exit.is_none()
            && !select
            && !self.editor.source
            && range.is_empty()
        {
            self.html_navigation_exit(head, kind)
        } else {
            None
        };
        let endpoint = math_exit.or(mermaid_exit).or(html_exit).unwrap_or_else(|| match kind {
            "left" if !select && !range.is_empty() => range.start,
            "right" if !select && !range.is_empty() => range.end,
            "left" => {
                if !self.editor.source && head <= live_min {
                    self.next_visible_line(line, false)
                        .map_or(head, |prev| self.editor.doc.line_end(prev))
                } else if select
                    && !extending_picture_source
                    && !self.editor.source
                    && let Some(syntax) = self.editor.view_syntax()
                    && let Some(step) = super::super::reveal::step_visual_selection(
                        &self.editor.doc,
                        syntax,
                        self.editor.selection.anchor,
                        head,
                        false,
                        live_min,
                        self.editor.doc.line_end(line),
                    )
                {
                    match step {
                        super::super::reveal::VisualStep::Offset(next) => next,
                        super::super::reveal::VisualStep::PrevLine => self
                            .next_visible_line(line, false)
                            .map_or(live_min, |prev| self.editor.doc.line_end(prev)),
                        super::super::reveal::VisualStep::NextLine => head,
                    }
                } else {
                    self.editor.doc.grapheme(head, false).max(live_min)
                }
            }
            "right" => {
                let line_end = self.editor.doc.line_end(line);
                if !self.editor.source && head >= line_end {
                    self.next_visible_line(line, true)
                        .map_or(head, |next| self.live_content_start(next))
                } else if select
                    && !extending_picture_source
                    && !self.editor.source
                    && let Some(syntax) = self.editor.view_syntax()
                    && let Some(step) = super::super::reveal::step_visual_selection(
                        &self.editor.doc,
                        syntax,
                        self.editor.selection.anchor,
                        head,
                        true,
                        live_min,
                        line_end,
                    )
                {
                    match step {
                        super::super::reveal::VisualStep::Offset(next) => next,
                        super::super::reveal::VisualStep::NextLine => self
                            .next_visible_line(line, true)
                            .map_or(line_end, |next| self.live_content_start(next)),
                        super::super::reveal::VisualStep::PrevLine => head,
                    }
                } else {
                    self.editor.doc.grapheme(head, true)
                }
            }
            "home" => {
                if !self.editor.source {
                    live_min
                } else {
                    start
                }
            }
            "end" => {
                if !self.editor.source
                    && let Some(syntax) = self.editor.analysis()
                    && ((syntax.code_block_at(head).is_some_and(|block| {
                        block.fenced
                            && block.content.is_empty()
                            && block.close_line.as_ref().is_some_and(|c| head == c.start)
                    })) || (syntax.front_matter_body().is_some_and(|b| b.is_empty())
                        && line > 0
                        && syntax.front_matter_fence(start)
                        && head == start))
                {
                    start
                } else {
                    self.editor.doc.line_end(line)
                }
            }
            "start" => {
                if !self.editor.source && self.is_live_hidden_line(0) {
                    self.next_visible_line(0, true)
                        .map_or(0, |first| self.live_content_start(first))
                } else {
                    self.live_content_start(0)
                }
            }
            "finish" => {
                let end = self.editor.doc.len();
                if !self.editor.source {
                    let last = self.editor.doc.line_at(end);
                    if self.is_live_hidden_line(last) {
                        self.next_visible_line(last, false)
                            .map_or(end, |prev| self.editor.doc.line_end(prev))
                    } else {
                        end
                    }
                } else {
                    end
                }
            }
            "up" | "down" => {
                let forward = kind == "down";
                let layouts = self.editor.layouts.borrow();
                let cur_entry = layouts.range(..=head).next_back().filter(|(_, g)| {
                    let p = g.projection();
                    head >= p.source_start && head <= p.source_end
                });
                let pref_x = if let Some(x) = self.editor.preferred_x.get() {
                    Some(x)
                } else {
                    let computed = cur_entry.and_then(|(_, g)| g.position(head).map(|p| p.x));
                    if let Some(x) = computed {
                        self.editor.preferred_x.set(Some(x));
                    }
                    computed
                };
                // 1. 先尝试在当前行的软折行视觉子行内按 preferred_x 步进。
                let in_row = cur_entry.and_then(|(_, g)| {
                    let x = pref_x?;
                    g.step_visual_subline(head, x, forward)
                });
                if let Some(next_off) = in_row.filter(|&o| o != head) {
                    next_off
                } else {
                    let line_end = self.editor.doc.line_end(line);
                    // 2. 若当前源行被分页为多个渲染分段，先跨到同一源行的相邻分段。
                    let sibling_chunk = if let Some(wrap) = self.editor.active_picture_wrap(head) {
                        wrap.step_vertical(&self.editor.doc, &layouts, head, pref_x, forward)
                    } else {
                        cur_entry.and_then(|(&cur_key, _)| {
                            let x = pref_x?;
                            let next_geom = if forward {
                                layouts
                                    .range((
                                        std::ops::Bound::Excluded(cur_key),
                                        std::ops::Bound::Included(line_end),
                                    ))
                                    .next()
                                    .map(|(_, g)| g)
                            } else {
                                layouts.range(start..cur_key).next_back().map(|(_, g)| g)
                            }?;
                            Some(next_geom.byte_at_edge_subline(x, forward))
                        })
                    };
                    if let Some(next_off) = sibling_chunk.filter(|&o| o != head) {
                        next_off
                    } else {
                        // 兼容忽略单换行合并段落：离开时以该合并段落的首/末源行作为跨行起点。
                        let exit_line = cur_entry.map_or(line, |(_, g)| {
                            let p = g.projection();
                            if forward {
                                self.editor.doc.line_at(p.source_end)
                            } else {
                                self.editor.doc.line_at(p.source_start)
                            }
                        });
                        if let Some(target) = self.next_visible_line(exit_line, forward) {
                            let target_start = self.editor.doc.line_start(target);
                            let target_end = self.editor.doc.line_end(target);
                            let target_min = self.live_content_start(target);
                            // 3. 跨源行直接查找目标行 Geometry，向下取首视觉子行、向上取末视觉子行，
                            //    彻底避开 gap_before 段间距盲区。
                            let target_geom = if forward {
                                layouts
                                    .range(target_start..=target_end)
                                    .next()
                                    .or_else(|| {
                                        layouts
                                            .range(..target_start)
                                            .next_back()
                                            .filter(|(_, g)| g.projection().source_end >= target_start)
                                    })
                                    .map(|(_, g)| g)
                            } else {
                                layouts
                                    .range(..=target_end)
                                    .next_back()
                                    .filter(|(_, g)| g.projection().source_end >= target_start)
                                    .map(|(_, g)| g)
                            };
                            if let (Some(geom), Some(x)) = (target_geom, pref_x) {
                                geom.byte_at_edge_subline(x, forward)
                                    .clamp(target_min, target_end)
                            } else {
                                let col = head.saturating_sub(live_min);
                                self.editor
                                    .doc
                                    .floor_boundary((target_min + col).min(target_end))
                                    .max(target_min)
                            }
                        } else {
                            head
                        }
                    }
                }
            }
            _ => head,
        });
        let endpoint = if !self.editor.source
            && let Some(syntax) = self.editor.analysis()
        {
            let doc = &self.editor.doc;
            let landed_line = doc.line_at(endpoint);
            if let Some(block) = syntax.code_block_at(endpoint)
                && is_hidden_fence_line(doc, block, landed_line)
            {
                let open_line = doc.line_at(block.open_line.start);
                let close_line = block.close_line.as_ref().map(|c| doc.line_at(c.start));
                let (first_body, last_body) = code_block_body_lines(doc, block);
                let col = head.saturating_sub(start);
                match kind {
                    "left" => {
                        if landed_line == open_line {
                            self.next_visible_line(open_line, false)
                                .map_or(head, |prev| doc.line_end(prev))
                        } else {
                            doc.line_end(last_body)
                        }
                    }
                    "right" => {
                        if Some(landed_line) == close_line {
                            let c_line = close_line.unwrap();
                            self.next_visible_line(c_line, true)
                                .map_or(head, |next| self.live_content_start(next))
                        } else if !block.content.is_empty() {
                            self.live_content_start(first_body)
                        } else {
                            close_line.map_or(head, |c| doc.line_start(c))
                        }
                    }
                    "up" => {
                        if landed_line == open_line {
                            self.next_visible_line(open_line, false).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            let body_min = self.live_content_start(last_body);
                            doc.floor_boundary(
                                (body_min + col).min(doc.line_end(last_body)),
                            )
                            .max(body_min)
                        }
                    }
                    "down" => {
                        if landed_line == open_line {
                            if !block.content.is_empty() {
                                let body_min = self.live_content_start(first_body);
                                doc.floor_boundary(
                                    (body_min + col).min(doc.line_end(first_body)),
                                )
                                .max(body_min)
                            } else {
                                close_line.map_or(head, |c| doc.line_start(c))
                            }
                        } else if let Some(c_line) = close_line {
                            self.next_visible_line(c_line, true).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            head
                        }
                    }
                    _ => endpoint,
                }
            } else if self.is_live_hidden_line(landed_line) {
                let forward = matches!(kind, "right" | "down" | "start");
                self.next_visible_line(landed_line, forward)
                    .or_else(|| {
                        (!matches!(kind, "left" | "right" | "up" | "down"))
                            .then(|| self.next_visible_line(landed_line, !forward))
                            .flatten()
                    })
                    .map_or(head, |target| {
                        if matches!(kind, "left" | "finish") {
                            doc.line_end(target)
                        } else {
                            self.live_content_start(target)
                        }
                    })
            } else if !select || kind == "home" {
                endpoint.max(self.live_content_start(landed_line))
            } else {
                endpoint
            }
        } else {
            endpoint
        };
        let prev_mermaid = (!self.editor.source)
            .then(|| self.mermaid_block_at(head).map(|b| b.range.start))
            .flatten();
        let prev_html = (!self.editor.source)
            .then(|| self.html_block_at(head).map(|b| b.range.start))
            .flatten();
        self.picture.dismissed = None;
        self.picture.pending_expand_reveal = None;
        let retained_picture = if select {
            let selection = Selection {
                anchor: self.editor.selection.anchor,
                head: endpoint,
            };
            self.retain_picture_for_selection(prev_picture, selection)
        } else {
            self.picture.clear_selection_retention();
            None
        };
        let leaving_picture = prev_picture.filter(|&pic_start| {
            if retained_picture == Some(pic_start) {
                return false;
            }
            let still_on = self
                .editor
                .view_syntax()
                .and_then(|s| reveal::picture_by_start(s, pic_start))
                .is_some_and(|pic| {
                    if pic.block {
                        let line = self.editor.doc.line_at(endpoint.min(self.editor.doc.len()));
                        pic.range.start < self.editor.doc.line_end(line)
                            && self.editor.doc.line_start(line) < pic.range.end
                    } else {
                        pic.range.start <= endpoint && endpoint <= pic.range.end
                    }
                });
            !still_on
        });
        if let Some(pic_start) = leaving_picture {
            // 方向键离开已展开图片时，不在收起前用过期展开高度调用 `scroll_to_reveal_item`；
            // 改由 `AnchorPicture` 帧级收起补偿并在收起完成后按需揭示新光标位置。
            self.editor.place_caret(endpoint, select);
            self.picture.selected = None;
            let (picture_item, span_end_item) = self.picture_item_span(pic_start);
            self.picture.collapse_anchor = Some(
                super::super::source_reveal::RevealAnchorIntent::AnchorPicture {
                    picture_item,
                    span_end_item,
                },
            );
            self.picture.deferred_caret_reveal = Some(endpoint);
            let next_picture = self.active_picture_start(true);
            self.sync_source_reveals_for(
                super::super::source_reveal::RevealKind::Picture,
                next_picture,
            );
        } else {
            self.editor.move_to(endpoint, select);
            if !self.editor.source {
                let next_picture = self.active_picture_start(true);
                if next_picture != prev_picture {
                    self.sync_source_reveals_for(
                        super::super::source_reveal::RevealKind::Picture,
                        next_picture,
                    );
                }
            }
        }
        if let Some(emoji_start) = self.suggest.emoji_edit {
            let keep = self.editor.view_syntax().is_some_and(|s| {
                s.emojis
                    .iter()
                    .find(|e| e.range.start == emoji_start)
                    .is_some_and(|e| e.range.start < endpoint && endpoint < e.range.end)
            });
            if !keep {
                self.suggest.emoji_edit = None;
            }
        }
        if let Some((kind, start)) = prev_math_edit {
            let still_editing = self.math.edit == Some((kind, start))
                && self.math_by_start(start).is_some_and(|formula| {
                    let selection = self.editor.selection.range();
                    formula.kind == kind
                        && if kind == pumice_core::MathKind::Inline {
                            selection.start >= formula.range.start
                                && selection.end <= formula.range.end
                        } else {
                            selection.start <= formula.range.end
                                && selection.end >= formula.range.start
                        }
                });
            if !still_editing {
                if self.math.edit == Some((kind, start)) {
                    self.math.edit = None;
                }
                if kind == pumice_core::MathKind::Display {
                    self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Math, None);
                }
            }
        }
        let next_mermaid = (!self.editor.source)
            .then(|| self.mermaid_block_at(endpoint).map(|b| b.range.start))
            .flatten();
        if prev_mermaid != next_mermaid {
            if let Some(s) = prev_mermaid
                && self.diagram.edit == Some(s)
            {
                self.diagram.edit = None;
            }
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Mermaid, next_mermaid);
        }
        let next_html = (!self.editor.source)
            .then(|| self.html_block_at(endpoint).map(|b| b.range.start))
            .flatten();
        if prev_html != next_html {
            if let Some(s) = prev_html
                && self.html.edit == Some(s)
            {
                self.html.edit = None;
            }
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Html, next_html);
        }
        self.sync_editing_guard_on_cursor_move(cx);
        cx.notify();
    }

    pub(in super::super) fn erase(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        if let Some(span) = self.active_cell_span_containing(&range) {
            if range.is_empty() {
                let head = range.start.clamp(span.start, span.end);
                if (!forward && head <= span.start) || (forward && head >= span.end) {
                    return;
                }
                let other = self.editor.doc.grapheme(head, forward).clamp(span.start, span.end);
                let del = head.min(other)..head.max(other);
                if !del.is_empty() {
                    self.replace_cell_span(del.clone(), "", Selection::caret(del.start), cx);
                }
            } else {
                let clamped = range.start.clamp(span.start, span.end)
                    ..range.end.clamp(span.start, span.end);
                if !clamped.is_empty() {
                    self.replace_cell_span(
                        clamped.clone(),
                        "",
                        Selection::caret(clamped.start),
                        cx,
                    );
                }
            }
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            // 表格内的分隔符选区没有可删除文本，直接结束本次操作。
            self.replace_selection_in_single_table(table_range, range, "", cx);
            return;
        }
        if !self.editor.source && range.is_empty() {
            let text = self.editor.doc.snapshot().to_string();
            if let Some(plan) = pumice_core::plan_erase_with(
                &text,
                self.editor.selection,
                &self.editor.parsed,
                forward,
                self.effective_edit_options(),
            ) {
                let ordinary = self.editor.doc.grapheme(range.start, forward);
                let normal = ordinary.min(range.start)..ordinary.max(range.start);
                if plan.range != normal
                    || !plan.replacement.is_empty()
                    || plan.selection != Selection::caret(normal.start)
                    || plan.expand_owner.is_some()
                {
                    let moved_only = plan.range.is_empty() && plan.replacement.is_empty();
                    let next_head = plan.selection.head;
                    self.apply_plan(plan, cx);
                    // 退格进入上方表格/公式块/HTML 块时同步对应编辑态，避免光标留在隐藏行。
                    table::sync_table_after_selection_change(self);
                    if !self.table.is_active() {
                        if let Some(formula) = self.math_at(next_head)
                            && formula.kind == pumice_core::MathKind::Display
                        {
                            self.math.edit = Some((formula.kind, formula.range.start));
                            self.sync_source_reveals_for(
                                super::super::source_reveal::RevealKind::Math,
                                Some(formula.range.start),
                            );
                        } else if let Some(html_start) =
                            self.html_block_at(next_head).map(|h| h.range.start)
                        {
                            self.html.edit = Some(html_start);
                            self.sync_source_reveals_for(
                                super::super::source_reveal::RevealKind::Html,
                                Some(html_start),
                            );
                        }
                        if moved_only {
                            self.normalize_live_caret();
                        }
                    }
                    cx.notify();
                    return;
                }
            }
        }
        if range.is_empty() {
            if !forward
                && !self.editor.source
                && let Some(syntax) = self.editor.analysis()
                && let Some(block) = syntax.code_block_at(range.start)
                && block.fenced
            {
                let doc = &self.editor.doc;
                let cur_line = doc.line_at(range.start);
                let first_body_line = doc.line_at(block.content.start);
                let cur_ls = doc.line_start(cur_line);
                let cur_le = doc.line_end(cur_line);
                let at_first_body_start = range.start == block.content.start
                    || (cur_line == first_body_line
                        && range.start == syntax.code_line_content_start(block, cur_ls, cur_le));
                if at_first_body_start
                    && syntax.is_single_empty_code_body(block, &doc.slice(block.content.clone()))
                {
                    let full_start = block.range.start;
                    let full_end = block.close_line.as_ref().map_or(block.range.end, |c| c.end);
                    self.replace_with_selection(
                        full_start..full_end,
                        "",
                        Selection::caret(full_start),
                        cx,
                    );
                    return;
                }
            }
            if !forward && !self.editor.source {
                let doc = &self.editor.doc;
                let line = doc.line_at(range.start);
                let line_start = doc.line_start(line);
                if range.start == line_start
                    && line >= 1
                    && self
                        .editor
                        .analysis()
                        .is_some_and(|s| s.front_matter_fence(doc.line_start(line - 1)))
                {
                    if let Some(prev) = self.next_visible_line(line, false) {
                        self.editor.selection = Selection::caret(doc.line_end(prev));
                        self.editor.caret_on = true;
                        cx.notify();
                    }
                    return;
                }
                let in_verbatim = self
                    .editor
                    .analysis()
                    .is_some_and(|s| layout::is_in_verbatim_block(doc, s, line));
                if !in_verbatim
                    && range.start == line_start
                    && line >= 2
                    && self.is_live_hidden_line(line - 1)
                    && layout::is_blank_line(doc, line - 1)
                    && !self.is_live_hidden_line(line - 2)
                {
                    let prev_end = doc.line_end(line - 2);
                    self.replace_with_selection(
                        prev_end..line_start,
                        "",
                        Selection::caret(prev_end),
                        cx,
                    );
                    return;
                }
            }
            if forward
                && !self.editor.source
                && let doc = &self.editor.doc
                && let line = doc.line_at(range.start)
                && !self
                    .editor
                    .analysis()
                    .is_some_and(|s| layout::is_in_verbatim_block(doc, s, line))
                && range.start == doc.line_end(line)
                && line + 2 < doc.line_count()
                && self.is_live_hidden_line(line + 1)
                && layout::is_blank_line(doc, line + 1)
                && !self.is_live_hidden_line(line + 2)
            {
                let next_start = doc.line_start(line + 2);
                self.replace_with_selection(
                    range.start..next_start,
                    "",
                    Selection::caret(range.start),
                    cx,
                );
                return;
            }
            let next = self.editor.doc.grapheme(range.start, forward);
            self.replace(next.min(range.start)..next.max(range.start), "", cx);
        } else {
            self.replace(range, "", cx);
        }
    }

    pub(in super::super) fn erase_word(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        if let Some(span) = self.active_cell_span_containing(&range) {
            if range.is_empty() {
                let head = range.start.clamp(span.start, span.end);
                if (!forward && head <= span.start) || (forward && head >= span.end) {
                    return;
                }
                let other = self
                    .editor
                    .doc
                    .word_boundary(head, forward)
                    .clamp(span.start, span.end);
                let del = head.min(other)..head.max(other);
                if !del.is_empty() {
                    self.replace_cell_span(del.clone(), "", Selection::caret(del.start), cx);
                }
            } else {
                let clamped =
                    range.start.clamp(span.start, span.end)..range.end.clamp(span.start, span.end);
                if !clamped.is_empty() {
                    self.replace_cell_span(
                        clamped.clone(),
                        "",
                        Selection::caret(clamped.start),
                        cx,
                    );
                }
            }
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            self.replace_selection_in_single_table(table_range, range, "", cx);
            return;
        }
        if !range.is_empty() {
            self.replace(range, "", cx);
            return;
        }
        if self.editor.source {
            let target = self.editor.doc.word_boundary(range.start, forward);
            let del = target.min(range.start)..target.max(range.start);
            if !del.is_empty() {
                self.replace(del, "", cx);
            }
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        if let Some(plan) = pumice_core::plan_erase_word_with(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            forward,
            self.effective_edit_options(),
        ) {
            self.apply_plan(plan, cx);
        }
    }
}
