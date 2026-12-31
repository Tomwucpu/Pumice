//! 编辑器光标导航、可见行规范化、智能全选、块退出与退格/删除命令。

use std::ops::Range;

use gpui::*;
use pumice_core::{Document, MathDelimiter, MathKind, MathSpan, Selection};

use super::super::{
    EditorView, layout, reveal,
    source_reveal::RevealKind,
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

    pub(in super::super) fn next_keyboard_line(&self, line: usize, forward: bool) -> Option<usize> {
        let doc = &self.editor.doc;
        find_keyboard_line(line, self.editor.doc.line_count(), forward, |line| {
            if let Some(range) = self
                .editor
                .view_syntax()
                .and_then(|syntax| syntax.table_continuation_at(doc.line_start(line)))
                && table::rendered_table(self, range).is_some()
            {
                // 网格续行共用表头位置，上下键只解析一次整张表。
                return if forward {
                    KeyboardLine::SkipThrough(doc.line_at(range.end.saturating_sub(1)))
                } else {
                    KeyboardLine::Landing(doc.line_at(range.start))
                };
            }
            if self.is_keyboard_hidden_line(line) {
                KeyboardLine::SkipThrough(line)
            } else {
                KeyboardLine::Landing(line)
            }
        })
    }

    fn is_keyboard_hidden_line(&self, line: usize) -> bool {
        if !self.is_live_hidden_line(line) {
            return false;
        }
        let doc = &self.editor.doc;
        // 空公式没有正文行，允许方向键借开启围栏进入其空编辑区。
        !self.math_at(doc.line_end(line)).is_some_and(|formula| {
            formula.kind == pumice_core::MathKind::Display
                && formula.content.is_empty()
                && doc.line_at(formula.open.start) == line
        })
    }

    fn grid_navigation_target(
        &self,
        kind: &str,
        offset: usize,
        select: bool,
    ) -> Option<table::GridCaret> {
        if self.editor.source {
            return None;
        }
        let tables = &self.editor.view_syntax()?.tables;
        let range = table_at_keyboard_landing(&self.editor.doc, tables, offset)?;
        let collapse = !select
            && !self.editor.selection.range().is_empty()
            && matches!(kind, "left" | "right");
        let entry = if collapse {
            table::GridEntry::Nearest
        } else {
            match kind {
                "right" | "down" | "start" => table::GridEntry::First,
                "up" => table::GridEntry::LastStart,
                "left" | "finish" => table::GridEntry::LastEnd,
                _ => table::GridEntry::Nearest,
            }
        };
        let mut target = table::grid_entry(self, range.clone(), offset, entry)?;
        if select && matches!(kind, "left" | "right") {
            target.extend_into_cell(self, kind == "right");
        }
        Some(target)
    }

    pub(in super::super) fn navigate_out_of_grid(
        &mut self,
        range: Range<usize>,
        forward: bool,
        vertical: bool,
        select: bool,
        cx: &mut Context<Self>,
    ) {
        let doc = &self.editor.doc;
        let edge = if forward { range.end.saturating_sub(1) } else { range.start };
        let Some(line) = self.next_keyboard_line(doc.line_at(edge), forward) else {
            // 文档边界外没有可编辑位置时保留当前单元格。
            self.editor.caret_on = true;
            self.editor.request_keyboard_reveal(self.table.selected.map(|grid| (grid.start, grid.head)));
            cx.notify();
            return;
        };
        let kind = match (forward, vertical) {
            (true, true) => "down",
            (false, true) => "up",
            (true, false) => "right",
            (false, false) => "left",
        };
        let min = self.live_content_start(line);
        let end = doc.line_end(line);
        let x = self.table.preferred_x.map(px).filter(|_| vertical);
        self.editor.preferred_x.set(x);
        let endpoint = if let Some(x) = x {
            let layouts = self.editor.layouts.borrow();
            let geometry = if forward {
                layouts.range(doc.line_start(line)..=end).next()
            } else {
                layouts.range(..=end).next_back()
            };
            geometry
                .filter(|(_, geometry)| geometry.projection().source_end >= min)
                .map_or(if forward { min } else { end }, |(_, geometry)| {
                    geometry.byte_at_edge_subline(x, forward).clamp(min, end)
                })
        } else if forward {
            min
        } else {
            end
        };
        let grid = self.grid_navigation_target(kind, endpoint, select);
        let endpoint = if grid.is_none() && select && !vertical {
            let step = self.editor.view_syntax().and_then(|syntax| {
                reveal::step_visual_selection(
                    doc,
                    syntax,
                    self.editor.selection.anchor,
                    endpoint,
                    forward,
                    min,
                    end,
                )
            });
            match step {
                Some(reveal::VisualStep::Offset(offset)) => offset.clamp(min, end),
                Some(_) => endpoint,
                None => doc.grapheme(endpoint, forward).clamp(min, end),
            }
        } else {
            endpoint
        };
        self.apply_navigation_landing(endpoint, grid, select, cx);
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
        let in_display_math = self
            .math_at(head)
            .is_some_and(|formula| formula.kind == pumice_core::MathKind::Display);
        let in_mermaid = self.mermaid_block_at(head).is_some();
        let in_html = self.html_block_at(head).is_some();
        if in_display_math {
            self.math.edit = None;
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Math, None);
        } else if in_mermaid {
            self.diagram.edit = None;
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Mermaid, None);
        } else if in_html {
            self.html.edit = None;
            self.html.caret_in_preview = None;
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Html, None);
        }
        let in_special_exit_block = in_display_math
            || in_mermaid
            || in_html
            || self.editor.analysis().is_some_and(|md| {
                let doc = &self.editor.doc;
                let probe = head.min(doc.len());
                md.code_block_at(probe).is_some()
                    || probe
                        .checked_sub(1)
                        .and_then(|p| md.code_block_at(p))
                        .is_some_and(|b| b.content.start <= probe && probe <= b.range.end)
                    || md
                        .front_matter
                        .as_ref()
                        .is_some_and(|r| r.start <= probe && probe <= r.end)
                    || md.blocks.iter().any(|b| {
                        b.kind == pumice_core::BlockKind::Rule
                            && b.range.start <= probe
                            && probe < b.range.end
                    })
            });
        if in_special_exit_block {
            // 代码块 / 公式块 / HTML 块 / Front Matter / 分割线：保持退出并在下方新建可见段落块。
            self.apply_format(pumice_core::FormatCmd::InsertParagraphAfter, cx);
            return;
        }
        // 对标 Typora 1.14.18 `Ctrl+Enter`：列表/任务项内新建同项子段落，引用块内新建引用段落，不跳出容器。
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_enter_mode(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            pumice_core::EnterMode::Ctrl,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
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
        if !self.editor.source
            && let Some(formula) = self.math_at(self.editor.selection.head)
            && formula.delimiter != MathDelimiter::Fence
            && (formula.kind == MathKind::Display || formula.delimiter == MathDelimiter::Bracket)
            && let Some(selection) = smart_math_body_selection(
                &self.editor.doc.snapshot().to_string(),
                &formula,
                self.editor.selection,
            )
        {
            self.editor.selection = selection;
            self.editor.caret_on = true;
            cx.notify();
            return;
        }
        table::clear_grid_selection(self);
        self.editor.selection = Selection {
            anchor: 0,
            head: self.editor.doc.len(),
        };
        cx.notify();
    }

    /// 上下键优先走同一源码行的视觉子行和相邻分页，块级退出也遵守这个顺序。
    pub(in super::super) fn keyboard_visual_subline(&self, head: usize, forward: bool) -> Option<usize> {
        let layouts = self.editor.layouts.borrow();
        let current = layouts.range(..=head).next_back().filter(|(_, geometry)| {
            let projection = geometry.projection();
            (projection.source_start..=projection.source_end).contains(&head)
        });
        let x = self.editor.preferred_x.get()
            .or_else(|| current.and_then(|(_, geometry)| geometry.position(head).map(|position| position.x)));
        if let Some(offset) = current.and_then(|(_, geometry)| geometry.step_visual_subline(head, x?, forward))
            && offset != head
        {
            return Some(offset);
        }
        let doc = &self.editor.doc;
        if let Some(wrap) = self.editor.active_picture_wrap(head) {
            return wrap.step_vertical(doc, &layouts, head, x, forward)
                .filter(|&offset| offset != head);
        }
        let (&key, _) = current?;
        let x = x?;
        let line = doc.line_at(head);
        let sibling = if forward {
            layouts.range((std::ops::Bound::Excluded(key), std::ops::Bound::Included(doc.line_end(line))))
                .next()
        } else {
            let start = doc.line_start(line);
            if start >= key {
                return None;
            }
            layouts.range(start..key).next_back()
        };
        sibling.map(|(_, geometry)| geometry.byte_at_edge_subline(x, forward))
            .filter(|&offset| offset != head)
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
        if !matches!(kind, "up" | "down") {
            self.editor.preferred_x.set(None);
            self.table.preferred_x = None;
        }
        if !self.editor.source
            && match kind {
                "left" | "right" => table::grid_step_horizontal(self, kind == "right", select, cx),
                "up" | "down" => {
                    table::grid_step_vertical(self, if kind == "up" { -1 } else { 1 }, select, cx)
                }
                "home" | "end" => table::grid_line_edge(self, kind == "end", select, cx),
                _ => false,
            }
        {
            return;
        }
        let head = self.editor.selection.head;
        let range = self.editor.selection.range();
        // 已展开的图片源码按字素扩选，避免在边界处把可见源码当作折叠图片跳过。
        let extending_picture_source = select
            && self.active_picture_start(true)
                .and_then(|start| reveal::picture_by_start(self.editor.view_syntax()?, start))
                .is_some_and(|pic| match kind {
                    "left" => pic.range.start < head && head <= pic.range.end,
                    "right" => pic.range.contains(&head),
                    _ => false,
                });
        let line = self.editor.doc.line_at(head);
        let start = self.editor.doc.line_start(line);
        let live_min = self.live_content_start(line);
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
                    self.next_keyboard_line(line, false)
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
                            .next_keyboard_line(line, false)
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
                    self.next_keyboard_line(line, true)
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
                            .next_keyboard_line(line, true)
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
                if !self.editor.source && self.is_keyboard_hidden_line(0) {
                    self.next_keyboard_line(0, true)
                        .map_or(0, |first| self.live_content_start(first))
                } else {
                    self.live_content_start(0)
                }
            }
            "finish" => {
                let end = self.editor.doc.len();
                if !self.editor.source {
                    let last = self.editor.doc.line_at(end);
                    if self.is_keyboard_hidden_line(last) {
                        self.next_keyboard_line(last, false)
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
                if let Some(next_off) = self.keyboard_visual_subline(head, forward) {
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
                    if let Some(target) = self.next_keyboard_line(exit_line, forward) {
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
            _ => head,
        });
        let grid_target = self.grid_navigation_target(kind, endpoint, select);
        let endpoint = if grid_target.is_none()
            && !self.editor.source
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
                            self.next_keyboard_line(open_line, false)
                                .map_or(head, |prev| doc.line_end(prev))
                        } else {
                            doc.line_end(last_body)
                        }
                    }
                    "right" => {
                        if Some(landed_line) == close_line {
                            let c_line = close_line.unwrap();
                            self.next_keyboard_line(c_line, true)
                                .map_or(head, |next| self.live_content_start(next))
                        } else if !block.content.is_empty() {
                            self.live_content_start(first_body)
                        } else {
                            close_line.map_or(head, |c| doc.line_start(c))
                        }
                    }
                    "up" => {
                        if landed_line == open_line {
                            self.next_keyboard_line(open_line, false).map_or(head, |t| {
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
                            self.next_keyboard_line(c_line, true).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            head
                        }
                    }
                    _ => endpoint,
                }
            } else if self.is_keyboard_hidden_line(landed_line) {
                let forward = matches!(kind, "right" | "down" | "start");
                self.next_keyboard_line(landed_line, forward)
                    .or_else(|| {
                        (!matches!(kind, "left" | "right" | "up" | "down"))
                            .then(|| self.next_keyboard_line(landed_line, !forward))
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
        let grid_target = grid_target.or_else(|| self.grid_navigation_target(kind, endpoint, select));
        self.apply_navigation_landing(endpoint, grid_target, select, cx);
    }

    fn apply_navigation_landing(
        &mut self,
        endpoint: usize,
        grid_target: Option<table::GridCaret>,
        select: bool,
        cx: &mut Context<Self>,
    ) {
        let head = self.editor.selection.head;
        let prev_picture = self.active_picture_start(true);
        let prev_math_edit = self.math.edit;
        let formula = (!self.editor.source && grid_target.is_none())
            .then(|| self.math_at(endpoint))
            .flatten()
            .filter(|formula| {
                formula.kind == pumice_core::MathKind::Display
                    && (!select || formula.range.contains(&self.editor.selection.anchor))
                    && (endpoint < formula.range.end || self.editor.doc.line_at(endpoint)
                        == self.editor.doc.line_at(formula.range.end.saturating_sub(1)))
            });
        let endpoint = if let Some(target) = &grid_target {
            target.offset
        } else if let Some(formula) = &formula {
            let span = self.math_navigation_span(formula);
            endpoint.clamp(span.start, span.end)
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
        self.picture.deferred_caret_reveal = None;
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
            self.editor.place_caret(endpoint, select);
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
        if let Some(target) = grid_target {
            self.table.preferred_x = self.editor.preferred_x.get().map(f32::from);
            table::set_keyboard_cell(self, target);
        } else {
            if self.table.is_active() {
                table::sync_table_after_selection_change(self);
            }
            self.editor.request_keyboard_reveal(None);
        }
        if let Some(formula) = formula {
            self.math.edit = Some((pumice_core::MathKind::Display, formula.range.start));
            self.sync_source_reveals_for(
                super::super::source_reveal::RevealKind::Math,
                Some(formula.range.start),
            );
        } else if let Some((kind, start)) = prev_math_edit {
            let still_editing = self.math.edit == Some((kind, start))
                && self.math_by_start(start).is_some_and(|formula| {
                    let selection = self.editor.selection.range();
                    formula.kind == kind
                        && if kind == pumice_core::MathKind::Inline {
                            selection.start >= formula.range.start
                                && selection.end <= formula.range.end
                        } else {
                            formula.range.contains(&endpoint)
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
                self.html.caret_in_preview = None;
            }
            self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Html, next_html);
        }
        self.sync_editing_guard_on_cursor_move(cx);
        cx.notify();
    }

    /// 删除或换块后，将源码编辑态和展开动画与当前光标处的语法块对齐。
    pub(super) fn sync_wrapped_source_edits(&mut self, open_entered: bool) {
        if self.editor.source {
            return;
        }
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        let contains = |span: &Range<usize>| super::super::doc_span_contains_caret(doc, span, head);
        let prev_math = self.math.edit;
        let math = self.math_at(head).filter(|formula| contains(&formula.range));
        self.math.edit = math
            .map(|formula| (formula.kind, formula.range.start))
            .filter(|&edit| prev_math == Some(edit) || (open_entered && edit.0 == MathKind::Display))
            .or_else(|| self.empty_inline_math().and(prev_math));

        self.diagram.edit = self
            .mermaid_block_at(head)
            .filter(|block| contains(&block.range))
            .map(|block| block.range.start)
            .filter(|start| open_entered || self.diagram.edit == Some(*start));
        self.html.edit = self
            .html_block_at(head)
            .filter(|block| contains(&block.range))
            .map(|block| block.range.start)
            .filter(|start| open_entered || self.html.edit == Some(*start));
        if self.html.caret_in_preview != self.html.edit {
            self.html.caret_in_preview = None;
        }

        self.source_reveals
            .borrow_mut()
            .retain_sources(|kind, start| match kind {
                RevealKind::Math => self
                    .math_by_start(start)
                    .is_some_and(|formula| formula.kind == MathKind::Display),
                RevealKind::Mermaid => self
                    .mermaid_block_by_start(start)
                    .is_some_and(|block| block.range.start == start),
                RevealKind::Html => self.html_block_by_start(start).is_some(),
                RevealKind::Picture => true,
            });
        self.sync_source_reveals_for(
            RevealKind::Math,
            self.math
                .edit
                .filter(|(kind, _)| *kind == MathKind::Display)
                .map(|(_, start)| start),
        );
        self.sync_source_reveals_for(RevealKind::Mermaid, self.diagram.edit);
        self.sync_source_reveals_for(RevealKind::Html, self.html.edit);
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
                if !forward && head <= span.start {
                    table::grid_backspace_at_cell_start(self, cx);
                    return;
                }
                if forward && head >= span.end {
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
        if self.erase_in_html_preview(forward, false, cx) {
            return;
        }
        if self.collapsed_html_selection_edit(&range).is_some() {
            self.replace(range, "", cx);
            self.sync_wrapped_source_edits(false);
            return;
        }
        if !self.editor.source
            && !self.editor.is_large_plain_mode()
            && let Some(syntax) = self.editor.analysis()
        {
            let text = self.editor.doc.snapshot().to_string();
            if let Some(plan) = pumice_core::plan_erase_with(
                &text,
                self.editor.selection,
                syntax,
                forward,
                self.effective_edit_options(),
            ) {
                let is_custom = if range.is_empty() {
                    let ordinary = self.editor.doc.grapheme(range.start, forward);
                    let normal = ordinary.min(range.start)..ordinary.max(range.start);
                    plan.range != normal
                        || !plan.replacement.is_empty()
                        || plan.selection != Selection::caret(normal.start)
                        || plan.expand_owner.is_some()
                } else {
                    plan.range != range
                        || !plan.replacement.is_empty()
                        || plan.selection != Selection::caret(range.start)
                        || plan.expand_owner.is_some()
                };
                if is_custom {
                    self.apply_plan(plan, cx);
                    if !self.table.is_active() {
                        self.normalize_live_caret();
                    }
                    self.sync_wrapped_source_edits(!self.table.is_active());
                    cx.notify();
                    return;
                }
            }
        }
        if range.is_empty() {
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
        if !self.editor.source {
            table::sync_table_after_selection_change(self);
            self.sync_wrapped_source_edits(false);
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
                if !forward && head <= span.start {
                    table::grid_backspace_at_cell_start(self, cx);
                    return;
                }
                if forward && head >= span.end {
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
        if self.erase_in_html_preview(forward, true, cx) {
            return;
        }
        if !range.is_empty() {
            if self.try_apply_selection_erase(self.editor.selection, "", cx) {
                return;
            }
            self.replace(range, "", cx);
            if !self.editor.source {
                table::sync_table_after_selection_change(self);
                self.sync_wrapped_source_edits(false);
            }
            return;
        }
        let syntax = self.editor.analysis().filter(|_| {
            !self.editor.source && !self.editor.is_large_plain_mode()
        });
        let Some(syntax) = syntax else {
            let target = self.editor.doc.word_boundary(range.start, forward);
            let del = target.min(range.start)..target.max(range.start);
            if !del.is_empty() {
                self.replace(del, "", cx);
            }
            return;
        };
        let text = self.editor.doc.snapshot().to_string();
        if let Some(plan) = pumice_core::plan_erase_word_with(
            &text,
            self.editor.selection,
            syntax,
            forward,
            self.effective_edit_options(),
        ) {
            self.apply_plan(plan, cx);
            if !self.table.is_active() {
                self.normalize_live_caret();
            }
            self.sync_wrapped_source_edits(!self.table.is_active());
            cx.notify();
        }
    }
}

fn smart_math_body_selection(
    text: &str,
    formula: &MathSpan,
    selection: Selection,
) -> Option<Selection> {
    let body = pumice_core::display_math_body_range(text, formula);
    (!body.is_empty()
        && (body.start..=body.end).contains(&selection.head)
        && selection.range() != body)
        .then_some(Selection {
            anchor: body.start,
            head: body.end,
        })
}

enum KeyboardLine {
    Landing(usize),
    SkipThrough(usize),
}

fn find_keyboard_line(
    mut line: usize,
    line_count: usize,
    forward: bool,
    mut classify: impl FnMut(usize) -> KeyboardLine,
) -> Option<usize> {
    loop {
        let next = if forward {
            (line + 1 < line_count).then_some(line + 1)?
        } else {
            line.checked_sub(1)?
        };
        match classify(next) {
            KeyboardLine::Landing(target) => return Some(target),
            KeyboardLine::SkipThrough(target) => line = target,
        }
    }
}

fn table_at_keyboard_landing<'a>(
    doc: &Document,
    tables: &'a [Range<usize>],
    offset: usize,
) -> Option<&'a Range<usize>> {
    let line = doc.line_at(offset);
    // 容器内的表头可以从源行中部开始，续行则同属一个网格。
    let index = tables.partition_point(|table| table.start <= doc.line_end(line).max(offset));
    let range = tables.get(index.checked_sub(1)?)?;
    (offset < range.end || line == doc.line_at(range.end.saturating_sub(1))).then_some(range)
}

#[cfg(test)]
mod tests {
    use super::{
        KeyboardLine, find_keyboard_line, layout, smart_math_body_selection,
        table_at_keyboard_landing,
    };
    use pumice_core::{Document, Markdown, MarkdownOptions, Selection};
    use std::collections::HashSet;

    #[test]
    fn smart_math_select_all_selects_body_once_with_utf8_offsets() {
        for source in [
            "$$\n甲 + 乙\n$$",
            "\\[\n甲 + 乙\n\\]",
            "\\[甲 + 乙\\]",
            "> $$\n> 甲 + 乙\n> $$",
            "> \\[\n> 甲 + 乙\n> \\]",
        ] {
            let md = Markdown::parse_live(source, MarkdownOptions::all(), None);
            let formula = md.math.first().expect(source);
            let start = source.find('甲').unwrap();
            let end = source.find('乙').unwrap() + '乙'.len_utf8();
            let selection =
                smart_math_body_selection(source, formula, Selection::caret(end)).unwrap();
            assert_eq!(selection.range(), start..end, "{source}");
            assert!(smart_math_body_selection(source, formula, selection).is_none());
        }
    }

    #[test]
    fn keyboard_table_exit_skips_hidden_rows_and_respects_table_source_mode() {
        let source = "上方\n\n| Header |\n| --- |\n| 下 |\n\n底部";
        let doc = Document::new(source);
        let md = Markdown::parse(source);
        let header = 2;
        let body = 4;
        let visible = |line| visibility(&md, &doc, line, None);
        assert_eq!(find_keyboard_line(header, doc.line_count(), false, visible), Some(0));
        assert_eq!(find_keyboard_line(body, doc.line_count(), true, visible), Some(6));
        assert_eq!(find_keyboard_line(header, doc.line_count(), true, visible), Some(6));

        let source_tables = HashSet::from([md.tables[0].start]);
        let visible = |line| visibility(&md, &doc, line, Some(&source_tables));
        assert_eq!(find_keyboard_line(header, doc.line_count(), true, visible), Some(3));
    }

    #[test]
    fn keyboard_table_landing_handles_container_prefix_and_document_edges() {
        let source = "> | Header |\n> | --- |\n> | 下 |";
        let doc = Document::new(source);
        let md = Markdown::parse(source);
        let table = &md.tables[0];
        assert_eq!(table_at_keyboard_landing(&doc, &md.tables, 0), Some(table));
        assert_eq!(table_at_keyboard_landing(&doc, &md.tables, doc.len()), Some(table));
        let visible = |line| visibility(&md, &doc, line, None);
        assert_eq!(find_keyboard_line(0, doc.line_count(), false, visible), None);
        assert_eq!(find_keyboard_line(2, doc.line_count(), true, visible), None);

        let source = "| Header |\n| --- |\n\n正文";
        let doc = Document::new(source);
        let md = Markdown::parse(source);
        assert!(table_at_keyboard_landing(&doc, &md.tables, source.find("正文").unwrap()).is_none());
    }

    #[test]
    fn keyboard_table_navigation_skips_a_grid_in_one_step() {
        let mut checked = Vec::new();
        let next = find_keyboard_line(2, 300, true, |line| {
            checked.push(line);
            if line == 3 {
                KeyboardLine::SkipThrough(298)
            } else {
                KeyboardLine::Landing(line)
            }
        });
        assert_eq!(next, Some(299));
        assert_eq!(checked, [3, 299]);
    }

    fn visibility(md: &Markdown, doc: &Document, line: usize, tables: Option<&HashSet<usize>>) -> KeyboardLine {
        if layout::is_live_hidden_line_with(Some(md), doc, line, tables, false) {
            KeyboardLine::SkipThrough(line)
        } else {
            KeyboardLine::Landing(line)
        }
    }
}
