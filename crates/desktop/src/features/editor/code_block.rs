//! 代码块语言选择弹层与快捷复制交互控件。

use std::{cell::RefCell, collections::HashMap, ops::Range, time::Duration};

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Selection};

/// 代码块最近语言记忆与非换行模式下的横向滚动/内容宽度缓存。
#[derive(Default)]
pub(super) struct CodeScrollState {
    /// 窗口内最近一次使用过的代码块语言（供默认语言 `"__LAST"` 动态解析）。
    pub(super) last_lang: Option<String>,
    /// 关闭代码块自动换行时，按 `block.range.start` 记录的横向滚动偏移。
    pub(super) scroll_x: RefCell<HashMap<usize, f32>>,
    /// 关闭代码块自动换行时，按 `block.range.start` 记录的最新最大行内容宽度。
    pub(super) content_w: RefCell<HashMap<usize, f32>>,
    /// 关闭代码块自动换行时，按 `block.range.start` 记录的视口宽度。
    pub(super) viewport_w: RefCell<HashMap<usize, f32>>,
}

impl CodeScrollState {
    pub(super) fn clear_content_widths(&self) {
        self.content_w.borrow_mut().clear();
    }
}

use crate::ui::{
    DeferredPopoverPin, Field, MenuItem, MenuSurface, PopoverAlign, PopoverPlacement,
    actions::{BackTab, Dismiss, Down, Enter, Tab, Up},
    icons,
    theme::{ActiveTheme, MONO_FONT, Theme},
    tooltip::attach_anchored_tooltip,
};

pub const COMMON_LANGUAGES: &[&str] = &[
    "rust",
    "python",
    "typescript",
    "javascript",
    "diff",
    "json",
    "toml",
    "yaml",
    "markdown",
    "bash",
    "shell",
    "sh",
    "powershell",
    "sql",
    "go",
    "c",
    "cpp",
    "csharp",
    "java",
    "kotlin",
    "swift",
    "html",
    "css",
    "xml",
    "php",
    "ruby",
    "lua",
    "r",
    "mermaid",
    "latex",
    "dockerfile",
    "graphql",
    "ini",
    "plain",
];

/// 常用语言缩写/别名到规范语言名的映射表（供精确别名与别名前缀联想使用）。
const LANGUAGE_ALIASES: &[(&str, &str)] = &[
    ("js", "javascript"),
    ("jsx", "javascript"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("py", "python"),
    ("rs", "rust"),
    ("md", "markdown"),
    ("yml", "yaml"),
    ("ps1", "powershell"),
    ("pwsh", "powershell"),
    ("c++", "cpp"),
    ("cc", "cpp"),
    ("cxx", "cpp"),
    ("c#", "csharp"),
    ("cs", "csharp"),
    ("kt", "kotlin"),
    ("rb", "ruby"),
    ("tex", "latex"),
    ("gql", "graphql"),
    ("docker", "dockerfile"),
    ("txt", "plain"),
    ("text", "plain"),
    ("htm", "html"),
];

#[derive(Default)]
pub struct CodeBlockState {
    pub editing_block: Option<usize>,
    pub info_span: Option<Range<usize>>,
    pub lang_field: Option<Entity<Field>>,
    pub last_field_version: u64,
    pub suggest_index: usize,
    pub suggest_navigated: bool,
    pub copied_block: Option<usize>,
    pub copied_gen: u64,
    pub copied_timer: Option<Task<()>>,
    pub _lang_sub: Option<Subscription>,
}

impl CodeBlockState {
    pub fn is_editing(&self) -> bool {
        self.editing_block.is_some()
    }

    pub fn is_editing_block(&self, block_start: usize) -> bool {
        self.editing_block == Some(block_start)
    }

    pub fn is_copied(&self, block_start: usize) -> bool {
        self.copied_block == Some(block_start)
    }

    pub fn reset(&mut self) {
        self.editing_block = None;
        self.info_span = None;
        self.lang_field = None;
        self.last_field_version = 0;
        self.suggest_index = 0;
        self.suggest_navigated = false;
        self._lang_sub = None;
    }

    pub fn clear_copied(&mut self) {
        self.copied_block = None;
        self.copied_timer = None;
    }
}

pub fn lang_suggestions(query: &str) -> Vec<&'static str> {
    lang_suggestions_with_limit(query, 6)
}

/// 按 4 级确定性优先级返回语言候选列表（去重并截断至 `limit`）：
/// 1. Tier 0：精确匹配规范名（如 `java` 必排在 `javascript` 之前）；
/// 2. Tier 1：精确匹配常用别名（如 `js` → `javascript`、`c++` → `cpp`）；
/// 3. Tier 2：前缀匹配规范名（优先长度更短更贴近输入，同长度保持常用度顺序）；
/// 4. Tier 3：子串匹配规范名或别名前缀匹配（保持常用度顺序）。
pub fn lang_suggestions_with_limit(query: &str, limit: usize) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return COMMON_LANGUAGES.iter().copied().take(limit).collect();
    }
    let mut result: Vec<&'static str> = Vec::new();
    let mut push_unique = |lang: &'static str| {
        if !result.contains(&lang) {
            result.push(lang);
        }
    };

    // Tier 0: 精确匹配规范名。
    for &lang in COMMON_LANGUAGES {
        if lang == q {
            push_unique(lang);
        }
    }

    // Tier 1: 精确匹配常用别名。
    for &(alias, canonical) in LANGUAGE_ALIASES {
        if alias == q {
            push_unique(canonical);
        }
    }

    // Tier 2: 前缀匹配规范名，按长度升序（贴近输入长度）+ 原表常用度稳定排序。
    let mut prefix: Vec<(usize, &'static str)> = COMMON_LANGUAGES
        .iter()
        .enumerate()
        .filter(|(_, lang)| lang.starts_with(&q) && **lang != q)
        .map(|(idx, &lang)| (idx, lang))
        .collect();
    prefix.sort_by_key(|&(idx, lang)| (lang.len(), idx));
    for (_, lang) in prefix {
        push_unique(lang);
    }

    // Tier 3: 规范名子串匹配或别名前缀匹配。
    for &lang in COMMON_LANGUAGES {
        if lang.contains(&q) {
            push_unique(lang);
        }
    }
    for &(alias, canonical) in LANGUAGE_ALIASES {
        if alias.starts_with(&q) {
            push_unique(canonical);
        }
    }

    result.truncate(limit);
    result
}

/// 代码块语言编辑与复制所需的宿主编辑器接口。
pub trait CodeBlockHost: Sized + 'static {
    fn code_block_state(&self) -> &CodeBlockState;
    fn code_block_state_mut(&mut self) -> &mut CodeBlockState;
    fn doc_len(&self) -> usize;
    fn slice_doc(&self, range: Range<usize>) -> String;
    fn selection_head(&self) -> usize;
    fn code_block_content_start(&self, block_start: usize) -> Option<usize>;
    fn overlay_blocked(&self) -> bool {
        false
    }
    fn replace_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    );
    fn update_code_block_language(&mut self, block_start: usize, lang: Option<String>);
    /// 供宿主拦截缩进代码块语言选择并原子升级为围栏代码块；返回 `true` 表示已处理。
    fn try_apply_code_block_language(
        &mut self,
        _block_start: usize,
        _next_lang: &str,
        _cx: &mut Context<Self>,
    ) -> bool {
        false
    }
    fn leave_table(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn clear_composition(&mut self, cx: &mut Context<Self>);
    fn focus_editor(&self, window: &mut Window);
    fn is_readonly(&self) -> bool {
        false
    }
}

pub fn start_lang_edit<H: CodeBlockHost>(
    host: &mut H,
    block_start: usize,
    info_span: Range<usize>,
    current_lang: &str,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_readonly() {
        return;
    }
    host.leave_table(window, cx);
    host.clear_composition(cx);
    let theme = *cx.theme();
    let field = cx.new(|cx| {
        Field::new_mono(current_lang, cx)
            .inline_cell(
                px(11.5),
                px(18.),
                FontWeight::NORMAL,
                theme.text.primary,
                Alignment::Left,
                None,
            )
            .placeholder("语言")
    });
    field.update(cx, |field, cx| {
        field.select_all(cx);
        field.focus().focus(window);
    });
    let initial_version = field.read(cx).content_version();
    let sub = cx.observe(&field, |this, field, cx| {
        let ver = field.read(cx).content_version();
        let state = this.code_block_state_mut();
        // 仅在文本内容真实变化时重置候选下标，避免 Field 光标闪烁（530ms）导致上下键切选回弹。
        if state.last_field_version != ver {
            state.last_field_version = ver;
            state.suggest_index = 0;
            state.suggest_navigated = false;
            cx.notify();
        }
    });
    let state = host.code_block_state_mut();
    state.editing_block = Some(block_start);
    state.info_span = Some(info_span);
    state.lang_field = Some(field);
    state.last_field_version = initial_version;
    state.suggest_index = 0;
    state.suggest_navigated = false;
    state._lang_sub = Some(sub);
    cx.notify();
}

pub fn cancel_lang_edit<H: CodeBlockHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if !host.code_block_state().is_editing() {
        return;
    }
    host.code_block_state_mut().reset();
    host.focus_editor(window);
    cx.notify();
}

pub fn commit_lang_edit<H: CodeBlockHost>(
    host: &mut H,
    chosen: Option<&str>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some(block_start) = host.code_block_state().editing_block else {
        return;
    };
    let Some(info_span) = host.code_block_state().info_span.clone() else {
        cancel_lang_edit(host, window, cx);
        return;
    };
    let raw_text = host
        .code_block_state()
        .lang_field
        .as_ref()
        .map(|f| f.read(cx).text().to_string())
        .unwrap_or_default();
    let next_lang = chosen
        .map(str::to_owned)
        .unwrap_or(raw_text)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_owned();
    let next_lang = if next_lang == "plain" {
        String::new()
    } else {
        next_lang
    };

    host.code_block_state_mut().reset();

    if host.try_apply_code_block_language(block_start, &next_lang, cx) {
        host.focus_editor(window);
        cx.notify();
        return;
    }

    if info_span.end <= host.doc_len() {
        let current = host.slice_doc(info_span.clone());
        let delta = next_lang.len() as isize - (info_span.end - info_span.start) as isize;
        let caret = host
            .code_block_content_start(block_start)
            .map(|start| (start as isize + delta).max(0) as usize)
            .unwrap_or_else(|| host.selection_head());
        if current.trim() != next_lang {
            host.replace_with_selection(info_span, &next_lang, Selection::caret(caret), cx);
            host.update_code_block_language(
                block_start,
                (!next_lang.is_empty()).then_some(next_lang),
            );
        }
    }
    host.focus_editor(window);
    cx.notify();
}

fn move_lang_suggestion<H: CodeBlockHost>(
    host: &mut H,
    delta: isize,
    cx: &mut Context<H>,
) {
    let Some(field) = &host.code_block_state().lang_field else {
        return;
    };
    let suggestions = lang_suggestions(&field.read(cx).text());
    if suggestions.is_empty() {
        return;
    }
    let len = suggestions.len() as isize;
    let state = host.code_block_state_mut();
    let next = (state.suggest_index as isize + delta).rem_euclid(len) as usize;
    state.suggest_index = next;
    state.suggest_navigated = true;
    cx.notify();
}

/// 统一复制块源码文本并驱动 1.4 秒复制完成态。
pub fn copy_code_text<H: CodeBlockHost>(
    host: &mut H,
    block_start: usize,
    text: String,
    cx: &mut Context<H>,
) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    let epoch = {
        let state = host.code_block_state_mut();
        state.copied_gen = state.copied_gen.wrapping_add(1);
        state.copied_block = Some(block_start);
        state.copied_gen
    };
    let timer = cx.spawn(async move |weak, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(1400))
            .await;
        _ = weak.update(cx, |this, cx| {
            let state = this.code_block_state_mut();
            if state.copied_gen == epoch {
                state.copied_block = None;
                cx.notify();
            }
        });
    });
    host.code_block_state_mut().copied_timer = Some(timer);
    cx.notify();
}

pub fn copy_code_block<H: CodeBlockHost>(
    host: &mut H,
    block_start: usize,
    body_range: Range<usize>,
    cx: &mut Context<H>,
) {
    if body_range.end <= host.doc_len() {
        let text = host.slice_doc(body_range);
        copy_code_text(host, block_start, text, cx);
    }
}

pub fn render_lang_control<H: CodeBlockHost>(
    host: &H,
    block_start: usize,
    info_span: Range<usize>,
    language: Option<&str>,
    visible: bool,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let state = host.code_block_state();

    if state.is_editing_block(block_start)
        && let Some(field) = &state.lang_field
    {
        let query = field.read(cx).text().to_owned();
        let suggestions = std::rc::Rc::new(lang_suggestions(&query));
        let active_idx = state.suggest_index.min(suggestions.len().saturating_sub(1));
        let owner = entity.clone();

        let mut menu = MenuSurface::new(("code-lang-menu", block_start))
            .width(136.)
            .padding(4.)
            .radius(7.);
        for (idx, &lang) in suggestions.iter().enumerate() {
            let selected = idx == active_idx;
            let owner_item = owner.clone();
            menu = menu.child(
                MenuItem::new(("code-lang-opt", idx), lang)
                    .mono()
                    .height(24.)
                    .selected(selected)
                    .on_click(move |_, window, cx| {
                        owner_item.update(cx, |this, cx| {
                            commit_lang_edit(this, Some(lang), window, cx);
                        });
                    }),
            );
        }

        let enter_suggestions = suggestions.clone();
        let tab_suggestions = suggestions.clone();
        let navigated = state.suggest_navigated;
        return div()
            .id(("code-lang-edit", block_start))
            .relative()
            .w(px(110.))
            .key_context("Editor")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action({
                let owner = owner.clone();
                move |_: &Up, _, cx| {
                    owner.update(cx, |this, cx| move_lang_suggestion(this, -1, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &Down, _, cx| {
                    owner.update(cx, |this, cx| move_lang_suggestion(this, 1, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &Enter, window, cx| {
                    let chosen = enter_suggestions
                        .get(active_idx)
                        .copied()
                        .filter(|_| !query.trim().is_empty() || navigated);
                    owner.update(cx, |this, cx| commit_lang_edit(this, chosen, window, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &Tab, window, cx| {
                    let chosen = tab_suggestions.get(active_idx).copied();
                    owner.update(cx, |this, cx| commit_lang_edit(this, chosen, window, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &BackTab, window, cx| {
                    owner.update(cx, |this, cx| cancel_lang_edit(this, window, cx));
                }
            })
            .on_action(move |_: &Dismiss, window, cx| {
                owner.update(cx, |this, cx| cancel_lang_edit(this, window, cx));
            })
            .child(
                div()
                    .w_full()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(5.))
                    .bg(theme.surfaces.window_bg)
                    .border_1()
                    .border_color(theme.accent.primary)
                    .shadow(theme.shadow_focus_ring())
                    .child(field.clone()),
            )
            .when(!suggestions.is_empty() && !host.overlay_blocked(), |el| {
                el.child(
                    DeferredPopoverPin::new(menu)
                        .fill_anchor()
                        .placement(PopoverPlacement::AutoFlip)
                        .align(PopoverAlign::End)
                        .gap(4.)
                        .bottom_margin(28.)
                        .priority(1),
                )
            })
            .into_any_element();
    }

    let label = language
        .filter(|l| !l.is_empty())
        .map(|l| l.to_owned())
        .unwrap_or_else(|| "选择语言".to_owned());
    let has_lang = language.is_some_and(|l| !l.is_empty());
    let current = language.unwrap_or("").to_owned();
    let owner = entity.clone();

    div()
        .id(("code-lang-pill", block_start))
        .h(px(22.))
        .px(px(7.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(theme.surfaces.code_bg)
        .text_size(px(11.5))
        .font_family(MONO_FONT)
        .text_color(if has_lang {
            theme.text.secondary
        } else {
            theme.text.muted
        })
        .cursor_pointer()
        .when(!visible, |el| el.opacity(0.))
        .hover(move |el| el.bg(theme.states.hover).text_color(theme.text.primary))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let span = info_span.clone();
            let current = current.clone();
            owner.update(cx, |this, cx| {
                start_lang_edit(this, block_start, span, &current, window, cx);
            });
        })
        .child(label)
        .into_any_element()
}

/// 代码块与折叠预览卡片右上角工具条的底板样式变体。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarSurface {
    /// 嵌入源码卡片内部（与卡片同底，无额外边框）。
    InlineCard,
    /// 悬浮在折叠预览卡片右上角（带 1px 细边框防止与图表/正文混淆）。
    FloatingPreview,
}

/// 工具条 ElementId 作用域：卡片侧沿用既有 id，实时预览侧使用独立前缀避免同块 id 冲突。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarScope {
    Card,
    LivePreview,
}

impl ToolbarScope {
    fn id(self, block_start: usize, card: &'static str, live: &'static str) -> ElementId {
        let prefix = match self {
            Self::Card => card,
            Self::LivePreview => live,
        };
        (prefix, block_start).into()
    }
}

/// 预览卡片右上角悬浮工具条槽位（top/right 4px）。
pub fn floating_preview_toolbar_slot(toolbar: AnyElement) -> AnyElement {
    div()
        .absolute()
        .top(px(4.))
        .right(px(4.))
        .child(toolbar)
        .into_any_element()
}

/// 只读语言/类型标签（公式 LaTeX、mermaid、HTML），与可编辑语言胶囊保持一致的尺寸与表面风格。
pub fn render_readonly_lang_label(
    label: &'static str,
    visible: bool,
    surface: ToolbarSurface,
    theme: Theme,
) -> AnyElement {
    div()
        .h(px(22.))
        .px(px(7.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(theme.surfaces.code_bg)
        .when(surface == ToolbarSurface::FloatingPreview, |el| {
            el.border_1().border_color(theme.borders.subtle)
        })
        .text_size(px(11.5))
        .font_family(MONO_FONT)
        .text_color(theme.text.secondary)
        .when(!visible, |el| el.opacity(0.))
        .child(label)
        .into_any_element()
}

/// 块级源码/预览右上角统一图标复制按钮（450ms 悬停提示“复制”，点击后切为主色对勾）。
#[derive(IntoElement)]
pub struct BlockCopyButton {
    id: ElementId,
    copied: bool,
    surface: ToolbarSurface,
    on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl BlockCopyButton {
    pub fn new(
        id: impl Into<ElementId>,
        copied: bool,
        surface: ToolbarSurface,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            copied,
            surface,
            on_click: Box::new(on_click),
        }
    }
}

impl RenderOnce for BlockCopyButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let tip_id = self.id.clone();
        let tip_text: SharedString = if self.copied { "已复制" } else { "复制" }.into();
        let icon_path = if self.copied { icons::CHECK } else { icons::COPY };
        let icon_size = if self.copied { 12. } else { 13. };
        let mut el = div()
            .id(self.id)
            .w(px(22.))
            .h(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .bg(theme.surfaces.code_bg)
            .when(self.surface == ToolbarSurface::FloatingPreview, |el| {
                el.border_1().border_color(theme.borders.subtle)
            })
            .text_color(if self.copied {
                theme.accent.primary
            } else {
                theme.text.muted
            })
            .cursor_pointer()
            .hover(move |el| {
                el.bg(theme.states.hover).text_color(if self.copied {
                    theme.accent.primary
                } else {
                    theme.text.primary
                })
            });
        el = attach_anchored_tooltip(el, tip_id, tip_text, cx);
        let on_click = self.on_click;
        el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_click(event, window, cx);
            })
            .child(icons::inherit(icon_path, icon_size))
    }
}

/// 块级预览右上角图标预览按钮，样式与复制按钮一致，悬停提示“预览”。
#[derive(IntoElement)]
pub struct BlockPreviewButton {
    id: ElementId,
    surface: ToolbarSurface,
    on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

impl BlockPreviewButton {
    pub fn new(
        id: impl Into<ElementId>,
        surface: ToolbarSurface,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            surface,
            on_click: Box::new(on_click),
        }
    }
}

impl RenderOnce for BlockPreviewButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.theme();
        let tip_id = self.id.clone();
        let tip_text: SharedString = "预览".into();
        let mut el = div()
            .id(self.id)
            .w(px(22.))
            .h(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .bg(theme.surfaces.code_bg)
            .when(self.surface == ToolbarSurface::FloatingPreview, |el| {
                el.border_1().border_color(theme.borders.subtle)
            })
            .text_color(theme.text.muted)
            .cursor_pointer()
            .hover(move |el| el.bg(theme.states.hover).text_color(theme.text.primary));
        el = attach_anchored_tooltip(el, tip_id, tip_text, cx);
        let on_click = self.on_click;
        el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_click(event, window, cx);
            })
            .child(icons::inherit(icons::PREVIEW, 13.))
    }
}

/// 组装代码块 / 公式 / Mermaid / HTML 共享的右上角工具条。
#[allow(clippy::too_many_arguments)]
pub fn render_block_toolbar(
    block_start: usize,
    scope: ToolbarScope,
    label: Option<AnyElement>,
    copied: bool,
    visible: bool,
    surface: ToolbarSurface,
    on_preview: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_copy: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(scope.id(block_start, "source-toolbar", "live-source-toolbar"))
        .flex()
        .items_center()
        .gap(px(4.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!visible, |el| el.opacity(0.))
        .when_some(label, |el, label| el.child(label))
        .when_some(on_preview, |el, on_preview| {
            el.child(BlockPreviewButton::new(
                scope.id(block_start, "preview-block", "live-preview-block"),
                surface,
                on_preview,
            ))
        })
        .child(BlockCopyButton::new(
            scope.id(block_start, "copy-block", "live-copy-block"),
            copied,
            surface,
            on_copy,
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{lang_suggestions, lang_suggestions_with_limit};

    #[test]
    fn exact_canonical_match_always_outranks_longer_prefixes() {
        assert_eq!(lang_suggestions("java"), vec!["java", "javascript"]);
        assert_eq!(lang_suggestions("JAVA"), vec!["java", "javascript"]);

        let sh = lang_suggestions("sh");
        assert_eq!(sh[0], "sh");
        assert_eq!(sh[1], "shell");

        let c = lang_suggestions("c");
        assert_eq!(c[0], "c");
        assert!(c.contains(&"cpp"));
        assert!(c.contains(&"csharp"));

        let r = lang_suggestions("r");
        assert_eq!(r[0], "r");
        assert_eq!(r[1], "rust");
        assert_eq!(r[2], "ruby");
    }

    #[test]
    fn aliases_and_prefix_length_ranking_match_typing_intent() {
        for (query, expected_first) in [
            ("js", "javascript"),
            ("ts", "typescript"),
            ("py", "python"),
            ("rs", "rust"),
            ("md", "markdown"),
            ("yml", "yaml"),
            ("c++", "cpp"),
            ("c#", "csharp"),
            ("cs", "csharp"),
            ("kt", "kotlin"),
            ("rb", "ruby"),
            ("tex", "latex"),
            ("gql", "graphql"),
            ("ps1", "powershell"),
            ("docker", "dockerfile"),
            ("txt", "plain"),
        ] {
            let list = lang_suggestions_with_limit(query, 8);
            assert_eq!(
                list.first().copied(),
                Some(expected_first),
                "query={query}, got={list:?}"
            );
        }

        // 前缀匹配优先更短的规范名；同长度保持 COMMON_LANGUAGES 常用度先后顺序。
        assert_eq!(lang_suggestions("jav"), vec!["java", "javascript"]);
        assert_eq!(lang_suggestions("javas"), vec!["javascript"]);
        assert_eq!(lang_suggestions("ru"), vec!["rust", "ruby"]);
    }

    #[test]
    fn unknown_language_returns_empty_and_results_are_unique() {
        assert!(lang_suggestions("ziglang_unknown").is_empty());
        assert_eq!(lang_suggestions_with_limit("mer", 8), vec!["mermaid"]);

        let s = lang_suggestions_with_limit("s", 8);
        assert!(s.len() <= 8);
        let mut dedup = s.clone();
        dedup.sort_unstable();
        dedup.dedup();
        assert_eq!(s.len(), dedup.len());
    }
}
