//! 编辑器底部居中浮动胶囊工具栏（完整对标 Typora 1.14.9 布局、上弹/二级菜单、上下文启用态、窄宽折叠与隐藏提示态）。

use std::{
    cell::Cell,
    collections::{HashMap, hash_map::Entry},
    f32::consts::PI,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Point, Radians, SharedString,
    StatefulInteractiveElement, Styled, TextRun, Window, canvas, div, font,
    prelude::FluentBuilder as _, px,
};
use pumice_core::{AlertKind, FormatCmd};
use pumice_storage::ShortcutCommandId;

use super::Workspace;
use crate::{
    features::editor::{EditorToolbarSnapshot, ToolbarBlockKind, ToolbarListKind},
    ui::{
        AppShortcuts, DeferredPopoverPin, Divider, IconButton, IconButtonSize, MenuItem,
        MenuSurface, PopoverAlign, PopoverPlacement, SUBMENU_GAP,
        anim::{self, HoverAnimator, Tween},
        attach_anchored_tooltip, elevate_layer, icons,
        theme::{ActiveTheme, Theme, fade, mix},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarMenu {
    BlockStyle,
    List,
    More,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarSubmenu {
    Alert,
    CollapsedList,
    InlineFormat,
    Insert,
    CopyPasteAs,
}

/// 可在窄窗时按优先级依次折叠进「更多（…）」菜单的工具栏按钮。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarButton {
    Bold,
    Italic,
    Code,
    Link,
    Image,
    Quote,
    List,
}

/// 严格对齐 Typora 的窄宽折叠优先级：`列表 → 引用 → 图片 → 超链接 → 代码 → 斜体 → 加粗`。
pub const COLLAPSE_ORDER: &[ToolbarButton] = &[
    ToolbarButton::List,
    ToolbarButton::Quote,
    ToolbarButton::Image,
    ToolbarButton::Link,
    ToolbarButton::Code,
    ToolbarButton::Italic,
    ToolbarButton::Bold,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarEntry {
    BlockStyle,
    Divider,
    Button(ToolbarButton),
    More,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolbarLayout {
    pub visible: Vec<BarEntry>,
    pub collapsed: Vec<ToolbarButton>,
}

const FULL_TEMPLATE: &[BarEntry] = &[
    BarEntry::BlockStyle,
    BarEntry::Divider,
    BarEntry::Button(ToolbarButton::Bold),
    BarEntry::Button(ToolbarButton::Italic),
    BarEntry::Button(ToolbarButton::Code),
    BarEntry::Button(ToolbarButton::Link),
    BarEntry::Divider,
    BarEntry::Button(ToolbarButton::Image),
    BarEntry::Button(ToolbarButton::Quote),
    BarEntry::Button(ToolbarButton::List),
    BarEntry::Divider,
    BarEntry::More,
];

fn entry_width(entry: BarEntry) -> f32 {
    match entry {
        BarEntry::BlockStyle => 104.0,
        BarEntry::Divider => 9.0,
        BarEntry::Button(ToolbarButton::List) => 40.0,
        BarEntry::Button(_) => 30.0,
        BarEntry::More => 30.0,
    }
}

/// 清理首尾与相邻重复分隔线，保证胶囊视觉整洁。
fn clean_dividers(entries: Vec<BarEntry>) -> Vec<BarEntry> {
    let mut cleaned = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry == BarEntry::Divider {
            if cleaned.is_empty() || cleaned.last() == Some(&BarEntry::Divider) {
                continue;
            }
        }
        cleaned.push(entry);
    }
    while cleaned.last() == Some(&BarEntry::Divider) {
        cleaned.pop();
    }
    cleaned
}

fn measure_entries(entries: &[BarEntry]) -> f32 {
    let items_w: f32 = entries.iter().copied().map(entry_width).sum();
    let gaps_w = entries.len().saturating_sub(1) as f32 * 2.0;
    // 胶囊左右内边距 + 边框余量
    items_w + gaps_w + 16.0
}

/// 根据编辑区可用宽度计算胶囊显示项与折叠进「更多」菜单的按钮集合。
pub fn compute_toolbar_layout(content_w: f32) -> ToolbarLayout {
    let max_bar_w = (content_w - 32.0).max(160.0);
    let mut collapsed = Vec::new();
    loop {
        let raw: Vec<BarEntry> = FULL_TEMPLATE
            .iter()
            .copied()
            .filter(|entry| match entry {
                BarEntry::Button(btn) => !collapsed.contains(btn),
                _ => true,
            })
            .collect();
        let visible = clean_dividers(raw);
        if measure_entries(&visible) <= max_bar_w || collapsed.len() >= COLLAPSE_ORDER.len() {
            return ToolbarLayout { visible, collapsed };
        }
        collapsed.push(COLLAPSE_ORDER[collapsed.len()]);
    }
}

const BLOCK_BTN_MIN_W: f32 = 62.0;
const BLOCK_BTN_MAX_W: f32 = 128.0;
const BLOCK_BTN_FONT_SIZE: f32 = 12.5;
const BLOCK_BTN_CHROME_W: f32 = 8.0 * 2.0 + 4.0 + 10.0 + 4.0;
const LIST_BTN_W: f32 = 38.0;
const ICON_BTN_W: f32 = 28.0;
const TOOLBAR_ICON_SIZE: f32 = 14.0;
const DIVIDER_ENTRY_W: f32 = 7.0;
const PILL_GAP_W: f32 = 2.0;
const PILL_CHROME_W: f32 = 6.0 * 2.0 + 2.0;
const LABEL_TRANSITION: Duration = Duration::from_millis(180);
const CHEVRON_ROTATE: Duration = Duration::from_millis(180);
const HINT_FADE: Duration = Duration::from_millis(180);

const KEY_BLOCK_STYLE: &str = "tb-block-style";
const KEY_BOLD: &str = "tb-bold";
const KEY_ITALIC: &str = "tb-italic";
const KEY_CODE: &str = "tb-code";
const KEY_LINK: &str = "tb-link";
const KEY_IMAGE: &str = "tb-image";
const KEY_QUOTE: &str = "tb-quote";
const KEY_LIST: &str = "tb-list";
const KEY_MORE: &str = "tb-more";
const KEY_HINT_SETTINGS: &str = "toolbar-hint-open-settings";

const HINT_PREFIX: &str = "工具栏已隐藏，可从视图菜单、";
const HINT_LINK: &str = "偏好设置 → 外观";
const HINT_SUFFIX: &str = "或命令面板重新打开";

fn measure_text_width(
    text: &str,
    font_size: f32,
    weight: FontWeight,
    window: &Window,
    theme: Theme,
) -> f32 {
    let mut font_desc = font(theme.font());
    font_desc.weight = weight;
    let run = TextRun {
        len: text.len(),
        font: font_desc,
        color: theme.text.primary.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .shape_line(text.to_owned().into(), px(font_size), &[run], None)
            .width,
    )
    .ceil()
}

fn measure_block_style_width(block: ToolbarBlockKind, window: &Window, theme: Theme) -> f32 {
    let text_w = measure_text_width(block.label(), BLOCK_BTN_FONT_SIZE, FontWeight::MEDIUM, window, theme);
    (text_w + BLOCK_BTN_CHROME_W).clamp(BLOCK_BTN_MIN_W, BLOCK_BTN_MAX_W)
}

fn measure_capsule_width(entries: &[BarEntry], block_btn_w: f32) -> f32 {
    let items_w: f32 = entries
        .iter()
        .copied()
        .map(|entry| match entry {
            BarEntry::BlockStyle => block_btn_w,
            BarEntry::Divider => DIVIDER_ENTRY_W,
            BarEntry::Button(ToolbarButton::List) => LIST_BTN_W,
            BarEntry::Button(_) => ICON_BTN_W,
            BarEntry::More => ICON_BTN_W,
        })
        .sum();
    let gaps_w = entries.len().saturating_sub(1) as f32 * PILL_GAP_W;
    items_w + gaps_w + PILL_CHROME_W
}

fn measure_hint_width(content_w: f32, window: &Window, theme: Theme) -> f32 {
    let prefix_w = measure_text_width(HINT_PREFIX, 12.5, FontWeight::NORMAL, window, theme);
    let link_w = measure_text_width(HINT_LINK, 12.5, FontWeight::SEMIBOLD, window, theme) + 8.0;
    let suffix_w = measure_text_width(HINT_SUFFIX, 12.5, FontWeight::NORMAL, window, theme);
    // 左 16 + 右 6 + 边框 2 + 3 段 6px 间距 + 20px 关闭按钮 + 4px 余量
    let ideal = prefix_w + link_w + suffix_w + 16.0 + 6.0 + 2.0 + 6.0 * 3.0 + 20.0 + 4.0;
    let max_w = (content_w - 24.0).max(200.0);
    ideal.min(max_w)
}

pub struct EditorToolbarState {
    pub open_menu: Option<ToolbarMenu>,
    pub open_submenu: Option<ToolbarSubmenu>,
    pub hint_mode: bool,
    pub bar_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub menu_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
    submenu_row_bounds: [Rc<Cell<Bounds<Pixels>>>; 5],
    pub menu_gen: usize,
    pub last_snapshot: Option<EditorToolbarSnapshot>,
    block_w: Tween,
    pill_w: Tween,
    layout_initialized: bool,
    last_block_kind: Option<ToolbarBlockKind>,
    prev_block_label: Option<&'static str>,
    block_label_t: Tween,
    hover: HoverAnimator,
    active_tweens: HashMap<&'static str, Tween>,
    block_chevron_t: Tween,
    list_chevron_t: Tween,
    visibility: Tween,
    visibility_initialized: bool,
    hint_fade_t: Tween,
    last_hint_mode: bool,
}

impl Default for EditorToolbarState {
    fn default() -> Self {
        Self {
            open_menu: None,
            open_submenu: None,
            hint_mode: false,
            bar_bounds: Rc::default(),
            menu_bounds: Rc::default(),
            submenu_bounds: Rc::default(),
            submenu_row_bounds: std::array::from_fn(|_| Rc::default()),
            menu_gen: 0,
            last_snapshot: None,
            block_w: Tween::settled(BLOCK_BTN_MIN_W, anim::TOOLBAR_MORPH),
            pill_w: Tween::settled(0.0, anim::TOOLBAR_MORPH),
            layout_initialized: false,
            last_block_kind: None,
            prev_block_label: None,
            block_label_t: Tween::settled(1.0, LABEL_TRANSITION),
            hover: HoverAnimator::default(),
            active_tweens: HashMap::new(),
            block_chevron_t: Tween::settled(0.0, CHEVRON_ROTATE),
            list_chevron_t: Tween::settled(0.0, CHEVRON_ROTATE),
            visibility: Tween::settled(0.0, anim::OVERLAY),
            visibility_initialized: false,
            hint_fade_t: Tween::settled(1.0, HINT_FADE),
            last_hint_mode: false,
        }
    }
}

impl EditorToolbarState {
    /// 是否需要继续挂载工具栏节点（包含隐藏滑出动画期间）。
    pub fn should_render(&self) -> bool {
        self.visibility.target() > 0.5 || !self.visibility.is_idle_zero()
    }

    pub fn set_hover(&mut self, key: &'static str, hovered: bool, cx: &mut Context<Workspace>) {
        if self.hover.set_hover(key.into(), hovered, Instant::now()) {
            cx.notify();
        }
    }

    fn hover_progress(&self, key: &str) -> f32 {
        self.hover.progress(key)
    }

    fn active_progress(&self, key: &'static str, active: bool) -> f32 {
        self.active_tweens
            .get(key)
            .map_or(if active { 1.0 } else { 0.0 }, Tween::value)
    }

    fn set_active_target(
        &mut self,
        key: &'static str,
        active: bool,
        now: Instant,
        instant: bool,
    ) {
        let target = if active { 1.0 } else { 0.0 };
        match self.active_tweens.entry(key) {
            Entry::Occupied(mut entry) => entry.get_mut().set_target(target, now, instant),
            Entry::Vacant(entry) => {
                let mut tween = Tween::settled(if instant { target } else { 0.0 }, anim::HOVER);
                tween.set_target(target, now, instant);
                entry.insert(tween);
            }
        }
    }

    /// 每帧同步工具栏可见性、文字/布局目标宽度、块样式切换与按钮激活态补间。
    pub fn sync_frame(
        &mut self,
        visible: bool,
        snapshot: EditorToolbarSnapshot,
        content_w: f32,
        now: Instant,
        window: &Window,
        theme: Theme,
    ) {
        let layout = compute_toolbar_layout(content_w);
        let target_block_w = measure_block_style_width(snapshot.block, window, theme);
        let target_pill_w = if self.hint_mode {
            measure_hint_width(content_w, window, theme)
        } else {
            measure_capsule_width(&layout.visible, target_block_w)
        };
        self.sync_targets(visible, snapshot, target_block_w, target_pill_w, now);
    }

    /// 无窗口纯状态同步入口，供 `sync_frame` 与纯单元测试共用。
    pub(crate) fn sync_targets(
        &mut self,
        visible: bool,
        snapshot: EditorToolbarSnapshot,
        target_block_w: f32,
        target_pill_w: f32,
        now: Instant,
    ) {
        let vis_instant = !self.visibility_initialized;
        self.visibility_initialized = true;
        let was_hidden = self.visibility.is_idle_zero();
        self.visibility
            .set_target(if visible { 1.0 } else { 0.0 }, now, vis_instant);

        if !visible {
            self.hover.clear(false, now);
            self.block_chevron_t.set_target(0.0, now, false);
            self.list_chevron_t.set_target(0.0, now, false);
            return;
        }

        let snap_layout = !self.layout_initialized || was_hidden;
        self.layout_initialized = true;
        self.block_w.set_target(target_block_w, now, snap_layout);
        self.pill_w.set_target(target_pill_w, now, snap_layout);

        if self.hint_mode != self.last_hint_mode {
            self.last_hint_mode = self.hint_mode;
            if self.hint_mode {
                self.hint_fade_t = Tween::settled(0.0, HINT_FADE);
                self.hint_fade_t.set_target(1.0, now, false);
            } else {
                self.hint_fade_t = Tween::settled(1.0, HINT_FADE);
            }
        }

        if snap_layout {
            self.last_block_kind = Some(snapshot.block);
            self.prev_block_label = None;
            self.block_label_t = Tween::settled(1.0, LABEL_TRANSITION);
        } else if self.last_block_kind != Some(snapshot.block) {
            self.prev_block_label = self.last_block_kind.map(ToolbarBlockKind::label);
            self.last_block_kind = Some(snapshot.block);
            self.block_label_t = Tween::settled(0.0, LABEL_TRANSITION);
            self.block_label_t.set_target(1.0, now, false);
        }

        let block_open = !snapshot.readonly && self.open_menu == Some(ToolbarMenu::BlockStyle);
        let list_disabled = is_button_disabled(ToolbarButton::List, snapshot);
        let list_open = !list_disabled && self.open_menu == Some(ToolbarMenu::List);
        let list_active = !list_disabled && (snapshot.list.is_some() || list_open);
        let more_open = self.open_menu == Some(ToolbarMenu::More);

        self.block_chevron_t
            .set_target(if block_open { 1.0 } else { 0.0 }, now, snap_layout);
        self.list_chevron_t
            .set_target(if list_open { 1.0 } else { 0.0 }, now, snap_layout);

        let pairs = [
            (KEY_BLOCK_STYLE, block_open),
            (
                KEY_BOLD,
                !is_button_disabled(ToolbarButton::Bold, snapshot) && snapshot.bold,
            ),
            (
                KEY_ITALIC,
                !is_button_disabled(ToolbarButton::Italic, snapshot) && snapshot.italic,
            ),
            (
                KEY_CODE,
                !is_button_disabled(ToolbarButton::Code, snapshot) && snapshot.code,
            ),
            (
                KEY_LINK,
                !is_button_disabled(ToolbarButton::Link, snapshot) && snapshot.link,
            ),
            (KEY_IMAGE, false),
            (
                KEY_QUOTE,
                !is_button_disabled(ToolbarButton::Quote, snapshot) && snapshot.quote,
            ),
            (KEY_LIST, list_active),
            (KEY_MORE, more_open),
        ];
        for (key, active) in pairs {
            self.set_active_target(key, active, now, snap_layout);
        }
    }

    /// 推进所有运行中的补间；返回 `true` 时外部需请求下一动画帧。
    pub fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        running |= self.visibility.advance(now);
        running |= self.block_w.advance(now);
        running |= self.pill_w.advance(now);
        running |= self.block_label_t.advance(now);
        running |= self.block_chevron_t.advance(now);
        running |= self.list_chevron_t.advance(now);
        running |= self.hint_fade_t.advance(now);
        running |= self.hover.advance(now);
        for tween in self.active_tweens.values_mut() {
            running |= tween.advance(now);
        }
        if !self.block_label_t.is_running() {
            self.prev_block_label = None;
        }
        if self.visibility.is_idle_zero() && self.visibility.target() <= 0.0 {
            self.layout_initialized = false;
        }
        running
    }

    fn submenu_row_bounds(&self, sub: ToolbarSubmenu) -> Rc<Cell<Bounds<Pixels>>> {
        let idx = match sub {
            ToolbarSubmenu::Alert => 0,
            ToolbarSubmenu::CollapsedList => 1,
            ToolbarSubmenu::InlineFormat => 2,
            ToolbarSubmenu::Insert => 3,
            ToolbarSubmenu::CopyPasteAs => 4,
        };
        self.submenu_row_bounds[idx].clone()
    }

    fn clear_submenu_row_bounds(&self) {
        for slot in &self.submenu_row_bounds {
            slot.set(Bounds::default());
        }
    }

    pub fn toggle_menu(&mut self, menu: ToolbarMenu, cx: &mut Context<Workspace>) {
        self.menu_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.clear_submenu_row_bounds();
        if self.open_menu == Some(menu) {
            self.open_menu = None;
            self.open_submenu = None;
        } else {
            self.menu_gen += 1;
            self.open_menu = Some(menu);
            self.open_submenu = None;
        }
        cx.notify();
    }

    pub fn close_menus(&mut self, cx: &mut Context<Workspace>) -> bool {
        if self.open_menu.is_none() && self.open_submenu.is_none() {
            return false;
        }
        self.open_menu = None;
        self.open_submenu = None;
        self.menu_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.clear_submenu_row_bounds();
        cx.notify();
        true
    }

    pub fn set_submenu(&mut self, submenu: Option<ToolbarSubmenu>, cx: &mut Context<Workspace>) {
        if self.open_submenu != submenu {
            self.open_submenu = submenu;
            self.submenu_bounds.set(Bounds::default());
            cx.notify();
        }
    }

    pub fn enter_hint_mode(&mut self, cx: &mut Context<Workspace>) {
        self.open_menu = None;
        self.open_submenu = None;
        self.menu_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.clear_submenu_row_bounds();
        self.hint_mode = true;
        cx.notify();
    }

    pub fn reset_hint_mode(&mut self) {
        self.hint_mode = false;
    }
}

pub fn render_editor_toolbar(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    content_w: f32,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let vis = state.visibility.value().clamp(0.0, 1.0);
    let interactive = state.visibility.target() > 0.5;
    let bottom_offset = 14.0 - 12.0 * (1.0 - vis);
    let inner = if state.hint_mode {
        render_hidden_hint(state, interactive, entity, cx)
    } else {
        render_capsule_bar(snapshot, state, content_w, interactive, entity, window, cx)
    };

    div()
        .id("editor-toolbar-anchor")
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(bottom_offset))
        .opacity(vis)
        .flex()
        .justify_center()
        .child(elevate_layer(inner))
        .into_any_element()
}

fn render_hidden_hint(
    state: &EditorToolbarState,
    interactive: bool,
    entity: &Entity<Workspace>,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let owner_settings = entity.clone();
    let owner_settings_hover = entity.clone();
    let owner_close = entity.clone();
    let cur_pill_w = state.pill_w.value().max(180.0);
    let fade_t = state.hint_fade_t.value().clamp(0.0, 1.0);
    let link_hover = state.hover_progress(KEY_HINT_SETTINGS);

    div()
        .id("editor-toolbar-hidden-hint")
        .w(px(cur_pill_w))
        .h(px(34.))
        .pl(px(16.))
        .pr(px(6.))
        .rounded(px(18.))
        .bg(theme.surfaces.window_bg)
        .border_1()
        .border_color(theme.borders.subtle)
        .shadow(theme.shadow_popover())
        .overflow_hidden()
        .when(interactive, |el| {
            el.occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
        .flex()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .opacity(fade_t)
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(12.5))
                .text_color(theme.text.secondary)
                .whitespace_nowrap()
                .child(div().flex_shrink_0().child(HINT_PREFIX))
                .child(
                    div()
                        .id(KEY_HINT_SETTINGS)
                        .flex_shrink_0()
                        .px(px(4.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(fade(theme.states.hover, link_hover))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.accent.primary)
                        .when(interactive, |el| {
                            el.cursor(CursorStyle::PointingHand)
                                .on_hover(move |&hovered, _, cx| {
                                    owner_settings_hover.update(cx, |this, cx| {
                                        this.editor_toolbar
                                            .set_hover(KEY_HINT_SETTINGS, hovered, cx);
                                    });
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    owner_settings.update(cx, |this, cx| {
                                        this.dismiss_toolbar_hint_and_hide(cx);
                                        this.open_settings(window, cx);
                                    });
                                })
                        })
                        .child(HINT_LINK),
                )
                .child(div().flex_shrink_0().child(HINT_SUFFIX))
                .child(
                    div().flex_shrink_0().child(
                        IconButton::new("toolbar-hint-close", icons::CLOSE)
                            .size(IconButtonSize::Xs)
                            .icon_size(11.)
                            .tooltip("关闭")
                            .on_click(move |_, window, cx| {
                                if !interactive {
                                    return;
                                }
                                owner_close.update(cx, |this, cx| {
                                    this.dismiss_toolbar_hint_and_hide(cx);
                                    this.focus_active_editor(window, cx);
                                });
                            }),
                    ),
                ),
        )
        .into_any_element()
}

fn render_capsule_bar(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    content_w: f32,
    interactive: bool,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let layout = compute_toolbar_layout(content_w);
    let bar_bounds = state.bar_bounds.clone();
    let cur_pill_w = state.pill_w.value();

    let mut pill = div()
        .id("editor-toolbar-pill")
        .relative()
        .when(cur_pill_w > 1.0, |el| el.w(px(cur_pill_w)))
        .h(px(34.))
        .px(px(6.))
        .rounded(px(18.))
        .bg(theme.surfaces.window_bg)
        .border_1()
        .border_color(theme.borders.subtle)
        .shadow(theme.shadow_popover())
        .overflow_hidden()
        .when(interactive, |el| {
            el.occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        })
        .flex()
        .items_center()
        .gap(px(PILL_GAP_W))
        .child(
            canvas(
                move |bounds, _, _| {
                    bar_bounds.set(bounds);
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        );

    for (idx, entry) in layout.visible.iter().copied().enumerate() {
        match entry {
            BarEntry::BlockStyle => {
                pill = pill.child(render_block_style_button(
                    snapshot,
                    state,
                    interactive,
                    entity,
                    window,
                    cx,
                ));
            }
            BarEntry::Divider => {
                pill = pill.child(
                    div()
                        .id(("tb-sep", idx))
                        .flex_shrink_0()
                        .w(px(1.))
                        .h(px(18.))
                        .mx(px(3.))
                        .bg(fade(theme.borders.subtle, 0.9)),
                );
            }
            BarEntry::Button(btn) => {
                pill = pill.child(render_toolbar_button(
                    btn,
                    snapshot,
                    state,
                    interactive,
                    entity,
                    window,
                    cx,
                ));
            }
            BarEntry::More => {
                pill = pill.child(render_more_button(
                    snapshot,
                    state,
                    &layout.collapsed,
                    interactive,
                    entity,
                    window,
                    cx,
                ));
            }
        }
    }

    pill.into_any_element()
}

fn render_block_style_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    interactive: bool,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let disabled = snapshot.readonly || !interactive;
    let open = !disabled && state.open_menu == Some(ToolbarMenu::BlockStyle);
    let toggle_owner = entity.clone();
    let hover_owner = entity.clone();
    let cur_w = state.block_w.value().clamp(BLOCK_BTN_MIN_W, BLOCK_BTN_MAX_W);
    let active_t = state.active_progress(KEY_BLOCK_STYLE, open);
    let hover_t = if disabled {
        0.0
    } else {
        state.hover_progress(KEY_BLOCK_STYLE) * (1.0 - active_t)
    };
    let chevron_rot = Radians(PI * state.block_chevron_t.value());

    let label_t = state.block_label_t.value().clamp(0.0, 1.0);
    let label_slot: AnyElement = if let Some(prev_label) = state.prev_block_label
        && label_t < 0.999
    {
        let out_opacity = (1.0 - label_t * 1.45).clamp(0.0, 1.0);
        let in_opacity = ((label_t - 0.12) / 0.88).clamp(0.0, 1.0);
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .mt(px(-4.0 * label_t))
                    .opacity(out_opacity)
                    .whitespace_nowrap()
                    .child(prev_label),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .mt(px(4.0 * (1.0 - label_t)))
                    .opacity(in_opacity)
                    .whitespace_nowrap()
                    .child(snapshot.block.label()),
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .child(snapshot.block.label())
            .into_any_element()
    };

    let trigger = div()
        .id(KEY_BLOCK_STYLE)
        .relative()
        .flex_shrink_0()
        .w(px(cur_w))
        .h(px(26.))
        .px(px(8.))
        .rounded(px(7.))
        .bg(fade(theme.states.selected, active_t))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .text_size(px(BLOCK_BTN_FONT_SIZE))
        .font_weight(FontWeight::MEDIUM)
        .when(disabled, |el| {
            el.opacity(0.45)
                .cursor(CursorStyle::Arrow)
                .text_color(theme.text.muted)
        })
        .when(!disabled, |el| {
            el.cursor(CursorStyle::PointingHand)
                .text_color(theme.text.primary)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    toggle_owner.update(cx, |this, cx| {
                        this.editor_toolbar.toggle_menu(ToolbarMenu::BlockStyle, cx);
                    });
                })
        })
        .when(hover_t > 0.01, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(7.))
                    .bg(fade(theme.states.hover, hover_t)),
            )
        })
        .child(label_slot)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .child(
                    icons::icon(icons::CHEVRON_DOWN, 10., theme.text.muted)
                        .with_rotation(chevron_rot),
                ),
        );

    let trigger_el: AnyElement = if open || !interactive {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, KEY_BLOCK_STYLE.into(), "块样式".into(), cx)
            .into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_block_style_menu(snapshot, state, entity, window, cx);
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::Above)
            .align(PopoverAlign::Start)
            .fill_anchor()
            .gap(8.)
    });

    div()
        .id("tb-block-style-hover")
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .when(!disabled, |el| {
            el.on_hover(move |&hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.editor_toolbar
                        .set_hover(KEY_BLOCK_STYLE, hovered, cx);
                });
            })
        })
        .child(trigger_el)
        .children(popover)
        .into_any_element()
}

fn is_button_disabled(btn: ToolbarButton, snapshot: EditorToolbarSnapshot) -> bool {
    if snapshot.readonly {
        return true;
    }
    match btn {
        ToolbarButton::Bold
        | ToolbarButton::Italic
        | ToolbarButton::Code
        | ToolbarButton::Link => snapshot.inline_disabled,
        ToolbarButton::Image => snapshot.inline_disabled,
        ToolbarButton::Quote | ToolbarButton::List => snapshot.inline_disabled || snapshot.in_table,
    }
}

fn is_heading_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly
        || snapshot.block_disabled
        || snapshot.in_table
        || snapshot.in_footnote_or_link_def
}

fn is_heading_shift_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    is_heading_disabled(snapshot)
}

fn is_indent_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    is_button_disabled(ToolbarButton::List, snapshot) || (!snapshot.quote && snapshot.list.is_none())
}

fn is_inline_submenu_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.inline_disabled
}

fn is_insert_def_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.in_footnote_or_link_def || snapshot.in_front_matter
}

fn is_insert_footnote_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    is_insert_def_disabled(snapshot) || snapshot.inline_disabled
}

fn is_insert_block_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.in_front_matter
}

fn is_paragraph_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly || snapshot.in_table || snapshot.in_front_matter || snapshot.in_hr
}

fn is_code_fence_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    snapshot.readonly
        || snapshot.in_table
        || snapshot.in_front_matter
        || snapshot.in_indented_code
}

fn is_cut_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    !snapshot.can_cut
}

fn is_copy_disabled(snapshot: EditorToolbarSnapshot) -> bool {
    !snapshot.can_copy
}

fn render_toolbar_button(
    btn: ToolbarButton,
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    interactive: bool,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    if btn == ToolbarButton::List {
        return render_list_button(snapshot, state, interactive, entity, cx);
    }

    let (id, icon_path, tip, active): (&'static str, &'static str, SharedString, bool) = match btn {
        ToolbarButton::Bold => (
            KEY_BOLD,
            icons::BOLD,
            cx.tooltip_with_shortcut("**加粗**", ShortcutCommandId::FormatBold),
            snapshot.bold,
        ),
        ToolbarButton::Italic => (
            KEY_ITALIC,
            icons::ITALIC,
            cx.tooltip_with_shortcut("*斜体*", ShortcutCommandId::FormatItalic),
            snapshot.italic,
        ),
        ToolbarButton::Code => (
            KEY_CODE,
            icons::CODE,
            cx.tooltip_with_shortcut("`代码`", ShortcutCommandId::FormatInlineCode),
            snapshot.code,
        ),
        ToolbarButton::Link => (
            KEY_LINK,
            icons::LINK,
            cx.tooltip_with_shortcut("[超链接]()", ShortcutCommandId::FormatInsertLink),
            snapshot.link,
        ),
        ToolbarButton::Image => (
            KEY_IMAGE,
            icons::IMAGE,
            cx.tooltip_with_shortcut("![图像]()", ShortcutCommandId::InsertPicture),
            false,
        ),
        ToolbarButton::Quote => (
            KEY_QUOTE,
            icons::QUOTE,
            cx.tooltip_with_shortcut("> 引用", ShortcutCommandId::FormatQuote),
            snapshot.quote,
        ),
        ToolbarButton::List => unreachable!(),
    };

    let disabled = is_button_disabled(btn, snapshot) || !interactive;
    let theme = *cx.theme();
    let owner = entity.clone();
    let hover_owner = entity.clone();
    let _ = window;
    let active_t = state.active_progress(id, !disabled && active);
    let hover_t = if disabled {
        0.0
    } else {
        state.hover_progress(id) * (1.0 - active_t)
    };
    let fg = mix(
        mix(theme.text.secondary, theme.text.primary, hover_t),
        theme.accent.primary,
        active_t,
    );

    let button = div()
        .id(id)
        .relative()
        .flex_shrink_0()
        .w(px(ICON_BTN_W))
        .h(px(26.))
        .rounded(px(7.))
        .bg(fade(theme.states.selected, active_t))
        .flex()
        .items_center()
        .justify_center()
        .when(disabled, |el| {
            el.opacity(0.35)
                .text_color(theme.text.muted)
                .cursor_default()
        })
        .when(!disabled, |el| {
            el.cursor(CursorStyle::PointingHand)
                .text_color(fg)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        match btn {
                            ToolbarButton::Bold => {
                                apply_editor_format(this, FormatCmd::Bold, window, cx)
                            }
                            ToolbarButton::Italic => {
                                apply_editor_format(this, FormatCmd::Italic, window, cx);
                            }
                            ToolbarButton::Code => {
                                apply_editor_format(this, FormatCmd::Code, window, cx)
                            }
                            ToolbarButton::Link => {
                                apply_editor_format(this, FormatCmd::Link, window, cx)
                            }
                            ToolbarButton::Image => this.import_picture(window, cx),
                            ToolbarButton::Quote => {
                                apply_editor_format(this, FormatCmd::Quote, window, cx)
                            }
                            ToolbarButton::List => {}
                        }
                    });
                })
        })
        .when(hover_t > 0.01, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(7.))
                    .bg(fade(theme.states.hover, hover_t)),
            )
        })
        .child(icons::inherit(icon_path, TOOLBAR_ICON_SIZE));

    let button_el: AnyElement = if interactive {
        attach_anchored_tooltip(button, id.into(), tip, cx).into_any_element()
    } else {
        button.into_any_element()
    };

    div()
        .id((id, 1usize))
        .flex_shrink_0()
        .when(!disabled, |el| {
            el.on_hover(move |&hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.editor_toolbar.set_hover(id, hovered, cx);
                });
            })
        })
        .child(button_el)
        .into_any_element()
}

fn render_list_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    interactive: bool,
    entity: &Entity<Workspace>,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let disabled = is_button_disabled(ToolbarButton::List, snapshot) || !interactive;
    let open = !disabled && state.open_menu == Some(ToolbarMenu::List);
    let active = !disabled && (snapshot.list.is_some() || open);
    let icon_path = match snapshot.list {
        Some(ToolbarListKind::Ordered) => icons::LIST_ORDERED,
        Some(ToolbarListKind::Task) => icons::LIST_CHECK,
        _ => icons::LIST_BULLET,
    };
    let toggle_owner = entity.clone();
    let hover_owner = entity.clone();
    let active_t = state.active_progress(KEY_LIST, active);
    let hover_t = if disabled {
        0.0
    } else {
        state.hover_progress(KEY_LIST) * (1.0 - active_t)
    };
    let fg = mix(
        mix(theme.text.secondary, theme.text.primary, hover_t),
        theme.accent.primary,
        active_t,
    );
    let chevron_rot = Radians(PI * state.list_chevron_t.value());

    let trigger = div()
        .id(KEY_LIST)
        .relative()
        .flex_shrink_0()
        .w(px(LIST_BTN_W))
        .h(px(26.))
        .px(px(6.))
        .rounded(px(7.))
        .bg(fade(theme.states.selected, active_t))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .when(disabled, |el| {
            el.opacity(0.35)
                .text_color(theme.text.muted)
                .cursor_default()
        })
        .when(!disabled, |el| {
            el.cursor(CursorStyle::PointingHand)
                .text_color(fg)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    toggle_owner.update(cx, |this, cx| {
                        this.editor_toolbar.toggle_menu(ToolbarMenu::List, cx);
                    });
                })
        })
        .when(hover_t > 0.01, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(7.))
                    .bg(fade(theme.states.hover, hover_t)),
            )
        })
        .child(icons::inherit(icon_path, TOOLBAR_ICON_SIZE))
        .child(
            div()
                .flex()
                .items_center()
                .child(
                    icons::icon(icons::CHEVRON_DOWN, 9., theme.text.muted)
                        .with_rotation(chevron_rot),
                ),
        );

    let trigger_el: AnyElement = if open || !interactive {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, KEY_LIST.into(), "列表样式／移除块".into(), cx)
            .into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_list_menu(snapshot, state, entity, cx);
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::Above)
            .align(PopoverAlign::Start)
            .fill_anchor()
            .gap(8.)
    });

    div()
        .id("tb-list-hover")
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .when(!disabled, |el| {
            el.on_hover(move |&hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.editor_toolbar.set_hover(KEY_LIST, hovered, cx);
                });
            })
        })
        .child(trigger_el)
        .children(popover)
        .into_any_element()
}

fn render_more_button(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    collapsed: &[ToolbarButton],
    interactive: bool,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let open = interactive && state.open_menu == Some(ToolbarMenu::More);
    let toggle_owner = entity.clone();
    let hover_owner = entity.clone();
    let active_t = state.active_progress(KEY_MORE, open);
    let hover_t = if !interactive {
        0.0
    } else {
        state.hover_progress(KEY_MORE) * (1.0 - active_t)
    };
    let fg = mix(theme.text.secondary, theme.text.primary, (hover_t + active_t).min(1.0));

    let trigger = div()
        .id(KEY_MORE)
        .relative()
        .flex_shrink_0()
        .w(px(ICON_BTN_W))
        .h(px(26.))
        .rounded(px(7.))
        .bg(fade(theme.states.selected, active_t))
        .text_color(fg)
        .flex()
        .items_center()
        .justify_center()
        .when(interactive, |el| {
            el.cursor(CursorStyle::PointingHand)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    toggle_owner.update(cx, |this, cx| {
                        this.editor_toolbar.toggle_menu(ToolbarMenu::More, cx);
                    });
                })
        })
        .when(hover_t > 0.01, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(7.))
                    .bg(fade(theme.states.hover, hover_t)),
            )
        })
        .child(icons::inherit(icons::MORE_HORIZONTAL, TOOLBAR_ICON_SIZE));

    let trigger_el: AnyElement = if open || !interactive {
        trigger.into_any_element()
    } else {
        attach_anchored_tooltip(trigger, KEY_MORE.into(), "更多操作".into(), cx).into_any_element()
    };

    let popover = open.then(|| {
        let menu = render_more_menu(snapshot, state, collapsed, entity, window, cx);
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::Above)
            .align(PopoverAlign::End)
            .fill_anchor()
            .gap(8.)
    });

    div()
        .id("tb-more-hover")
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .when(interactive, |el| {
            el.on_hover(move |&hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.editor_toolbar.set_hover(KEY_MORE, hovered, cx);
                });
            })
        })
        .child(trigger_el)
        .children(popover)
        .into_any_element()
}

fn non_empty_bounds_contains(bounds: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
    f32::from(bounds.size.width) > 0.0
        && f32::from(bounds.size.height) > 0.0
        && bounds.contains(&pos)
}

/// 仅当点击同时落于胶囊工具栏、主菜单与二级子菜单之外时才关闭菜单（保留无遮罩穿透点击正文与一步切换按钮手感）。
fn should_dismiss_menu(
    pos: Point<Pixels>,
    bar_bounds: Bounds<Pixels>,
    menu_bounds: Bounds<Pixels>,
    submenu_bounds: Bounds<Pixels>,
) -> bool {
    !non_empty_bounds_contains(bar_bounds, pos)
        && !non_empty_bounds_contains(menu_bounds, pos)
        && !non_empty_bounds_contains(submenu_bounds, pos)
}

/// 计算提升到父菜单同级后的二级子菜单垂直偏移（相对父菜单顶/底边）。
fn submenu_anchor_offset(
    menu_bounds: Bounds<Pixels>,
    row_bounds: Bounds<Pixels>,
    align_bottom: bool,
    fallback_offset: f32,
) -> f32 {
    let measured =
        f32::from(menu_bounds.size.height) > 0.0 && f32::from(row_bounds.size.height) > 0.0;
    if !measured {
        return fallback_offset;
    }
    if align_bottom {
        (f32::from(menu_bounds.bottom()) - f32::from(row_bounds.bottom())).max(0.0)
    } else {
        (f32::from(row_bounds.top()) - f32::from(menu_bounds.top())).max(0.0)
    }
}

/// 包装已提升为父菜单同级节点的二级子菜单，复用实测行边界并保持 1px 悬停桥接间隙。
fn wrap_hoisted_submenu(
    sub: MenuSurface,
    state: &EditorToolbarState,
    sub_id: ToolbarSubmenu,
    menu_w: f32,
    open_left: bool,
    align_bottom: bool,
    fallback_offset: f32,
) -> AnyElement {
    let submenu_bounds_write = state.submenu_bounds.clone();
    let offset = submenu_anchor_offset(
        state.menu_bounds.get(),
        state.submenu_row_bounds(sub_id).get(),
        align_bottom,
        fallback_offset,
    );
    div()
        .absolute()
        .when(align_bottom, |el| el.bottom(px(offset)))
        .when(!align_bottom, |el| el.top(px(offset)))
        .when(open_left, |el| el.right(px(menu_w)).pr(px(SUBMENU_GAP)))
        .when(!open_left, |el| el.left(px(menu_w)).pl(px(SUBMENU_GAP)))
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
        .child(sub)
        .into_any_element()
}

fn measure_row_bounds(slot: Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            slot.set(bounds);
        },
        |_, _, _, _| (),
    )
    .absolute()
    .inset_0()
}

fn wrap_menu_with_dismiss(
    menu: MenuSurface,
    submenu: Option<AnyElement>,
    menu_w: f32,
    state: &EditorToolbarState,
    anim_key: &'static str,
    entity: &Entity<Workspace>,
) -> AnyElement {
    let bar_bounds = state.bar_bounds.clone();
    let menu_bounds = state.menu_bounds.clone();
    let menu_bounds_write = state.menu_bounds.clone();
    let submenu_bounds = state.submenu_bounds.clone();
    let owner_close = entity.clone();
    div()
        .relative()
        .w(px(menu_w))
        .on_mouse_down_out(move |event, _, cx| {
            if should_dismiss_menu(
                event.position,
                bar_bounds.get(),
                menu_bounds.get(),
                submenu_bounds.get(),
            ) {
                owner_close.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                });
            }
        })
        .child(anim::fade_slide_in(
            div()
                .relative()
                .w(px(menu_w))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            menu_bounds_write.set(bounds);
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(menu),
            (anim_key, state.menu_gen),
            6.,
            anim::OVERLAY,
        ))
        .when_some(submenu, |el, sub| el.child(sub))
        .into_any_element()
}

/// 判断二级子菜单向右展开是否会超出窗口右边界：
/// 优先使用实测的 `menu_bounds.right()`，首帧未测量时按主菜单对齐方式回退估算。
fn submenu_opens_left_from(
    menu_bounds: Bounds<Pixels>,
    bar_bounds: Bounds<Pixels>,
    vp_w: f32,
    align: PopoverAlign,
    menu_w: f32,
    sub_w: f32,
) -> bool {
    let menu_right = if f32::from(menu_bounds.size.width) > 0.0 {
        f32::from(menu_bounds.right())
    } else {
        match align {
            PopoverAlign::Start => f32::from(bar_bounds.left()) + menu_w,
            PopoverAlign::End => f32::from(bar_bounds.right()).max(menu_w + 8.0),
        }
    };
    menu_right + sub_w + 16.0 > vp_w
}

/// 判断二级子菜单向右展开是否会超出窗口右边界。
fn submenu_opens_left(
    state: &EditorToolbarState,
    window: &Window,
    align: PopoverAlign,
    menu_w: f32,
    sub_w: f32,
) -> bool {
    submenu_opens_left_from(
        state.menu_bounds.get(),
        state.bar_bounds.get(),
        f32::from(window.viewport_size().width),
        align,
        menu_w,
        sub_w,
    )
}

fn render_block_style_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let mut menu = MenuSurface::new("tb-block-style-menu")
        .width(214.)
        .padding(5.)
        .elevate(false);

    let clear_sub = |entity: &Entity<Workspace>| {
        let owner = entity.clone();
        move |hovered: &bool, _: &mut Window, cx: &mut App| {
            if *hovered {
                owner.update(cx, |this, cx| this.editor_toolbar.set_submenu(None, cx));
            }
        }
    };

    let heading_labels = [
        "一级标题",
        "二级标题",
        "三级标题",
        "四级标题",
        "五级标题",
        "六级标题",
    ];
    let heading_ids = [
        ShortcutCommandId::FormatHeading1,
        ShortcutCommandId::FormatHeading2,
        ShortcutCommandId::FormatHeading3,
        ShortcutCommandId::FormatHeading4,
        ShortcutCommandId::FormatHeading5,
        ShortcutCommandId::FormatHeading6,
    ];
    let heading_disabled = is_heading_disabled(snapshot);

    for level in 1..=6u8 {
        let active = snapshot.block == ToolbarBlockKind::Heading(level);
        let owner = entity.clone();
        let shortcut = cx.shortcut_text(heading_ids[(level - 1) as usize]);
        let label = heading_labels[(level - 1) as usize];
        menu = menu.child(
            MenuItem::new(("tb-heading", level as usize), label)
                .checkmark(active)
                .selected(active)
                .disabled(heading_disabled)
                .shortcut(shortcut)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        let cmd = if active {
                            FormatCmd::Paragraph
                        } else {
                            FormatCmd::Heading(level)
                        };
                        apply_editor_format(this, cmd, window, cx);
                    });
                }),
        );
    }

    let shift_disabled = is_heading_shift_disabled(snapshot);
    let promote_owner = entity.clone();
    let demote_owner = entity.clone();
    let para_active = snapshot.block == ToolbarBlockKind::Paragraph;
    let para_owner = entity.clone();
    menu = menu
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-promote-heading", "提升标题")
                .checkmark(false)
                .disabled(shift_disabled)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatPromoteHeading))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    promote_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::PromoteHeading, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-demote-heading", "降低标题")
                .checkmark(false)
                .disabled(shift_disabled)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatDemoteHeading))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    demote_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::DemoteHeading, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-paragraph", "段落")
                .checkmark(para_active)
                .selected(para_active)
                .disabled(is_paragraph_disabled(snapshot))
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatParagraph))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    para_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::Paragraph, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.));

    let table_active = snapshot.block == ToolbarBlockKind::Table;
    let table_owner = entity.clone();
    let code_active = snapshot.block == ToolbarBlockKind::Code;
    let code_owner = entity.clone();
    let math_active = snapshot.block == ToolbarBlockKind::Math;
    let math_owner = entity.clone();
    let alert_active = matches!(snapshot.block, ToolbarBlockKind::Alert(_));
    let alert_disabled = snapshot.inline_disabled || snapshot.in_table;
    let alert_sub_open = !alert_disabled && state.open_submenu == Some(ToolbarSubmenu::Alert);
    let alert_hover_owner = entity.clone();
    let alert_click_owner = entity.clone();
    let rule_active = snapshot.block == ToolbarBlockKind::Rule;
    let rule_disabled = snapshot.inline_disabled || snapshot.in_table;
    let rule_owner = entity.clone();
    let open_left = submenu_opens_left(state, window, PopoverAlign::Start, 214., 168.);

    let mut hoisted_submenu: Option<AnyElement> = None;
    let alert_row = {
        let row = div()
            .relative()
            .child(measure_row_bounds(
                state.submenu_row_bounds(ToolbarSubmenu::Alert),
            ))
            .child(
                MenuItem::new("tb-alert-parent", "警告框")
                    .checkmark(alert_active)
                    .selected(alert_active || alert_sub_open)
                    .disabled(alert_disabled)
                    .trailing_icon(icons::CHEVRON_RIGHT)
                    .on_hover(move |hovered, _, cx| {
                        if *hovered && !alert_disabled {
                            alert_hover_owner.update(cx, |this, cx| {
                                this.editor_toolbar
                                    .set_submenu(Some(ToolbarSubmenu::Alert), cx);
                            });
                        }
                    })
                    .on_click(move |_, _, cx| {
                        if !alert_disabled {
                            alert_click_owner.update(cx, |this, cx| {
                                let next = (this.editor_toolbar.open_submenu
                                    != Some(ToolbarSubmenu::Alert))
                                .then_some(ToolbarSubmenu::Alert);
                                this.editor_toolbar.set_submenu(next, cx);
                            });
                        }
                    }),
            );
        if alert_sub_open {
            let mut sub = MenuSurface::new("tb-alert-submenu")
                .width(164.)
                .padding(5.)
                .elevate(false);
            let kinds = [
                (AlertKind::Note, "提醒内容"),
                (AlertKind::Tip, "建议内容"),
                (AlertKind::Important, "重要内容"),
                (AlertKind::Warning, "警告内容"),
                (AlertKind::Caution, "注意内容"),
            ];
            for (idx, (kind, label)) in kinds.into_iter().enumerate() {
                let checked = snapshot.block == ToolbarBlockKind::Alert(kind);
                let owner = entity.clone();
                sub = sub.child(
                    MenuItem::new(("tb-alert-kind", idx), label)
                        .checkmark(checked)
                        .selected(checked)
                        .on_click(move |_, window, cx| {
                            owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, FormatCmd::Alert(kind), window, cx);
                            });
                        }),
                );
            }
            hoisted_submenu = Some(wrap_hoisted_submenu(
                sub,
                state,
                ToolbarSubmenu::Alert,
                214.,
                open_left,
                true,
                33.,
            ));
        }
        row
    };

    menu = menu
        .child(
            MenuItem::new("tb-table", "表格")
                .checkmark(table_active)
                .selected(table_active)
                .disabled(snapshot.readonly || snapshot.in_front_matter)
                .shortcut(cx.shortcut_text(ShortcutCommandId::InsertTable))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    table_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        this.open_table_modal(window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-code-block", "代码块")
                .checkmark(code_active)
                .selected(code_active)
                .disabled(is_code_fence_disabled(snapshot))
                .shortcut(cx.shortcut_text(ShortcutCommandId::InsertCodeFence))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    code_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::CodeFence, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-math-block", "公式块")
                .checkmark(math_active)
                .selected(math_active)
                .disabled(snapshot.readonly || snapshot.in_table || snapshot.in_front_matter)
                .shortcut(cx.shortcut_text(ShortcutCommandId::InsertMathBlock))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    math_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::MathBlock, window, cx);
                    });
                }),
        )
        .child(alert_row)
        .child(
            MenuItem::new("tb-hr", "水平分割线")
                .checkmark(rule_active)
                .selected(rule_active)
                .disabled(rule_disabled)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    rule_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::HorizontalRule, window, cx);
                    });
                }),
        );

    wrap_menu_with_dismiss(
        menu,
        hoisted_submenu,
        214.,
        state,
        "tb-block-menu-anim",
        entity,
    )
}

fn render_list_menu_items(
    snapshot: EditorToolbarSnapshot,
    prefix: &'static str,
    entity: &Entity<Workspace>,
    cx: &App,
) -> Vec<AnyElement> {
    let disabled = is_button_disabled(ToolbarButton::List, snapshot);
    let items = [
        (
            "ordered",
            "有序列表",
            cx.shortcut_text(ShortcutCommandId::FormatOrderedList),
            icons::LIST_ORDERED,
            snapshot.list == Some(ToolbarListKind::Ordered),
            FormatCmd::OrderedList,
        ),
        (
            "unordered",
            "无序列表",
            cx.shortcut_text(ShortcutCommandId::FormatUnorderedList),
            icons::LIST_BULLET,
            snapshot.list == Some(ToolbarListKind::Unordered),
            FormatCmd::UnorderedList,
        ),
        (
            "task",
            "任务列表",
            SharedString::default(),
            icons::LIST_CHECK,
            snapshot.list == Some(ToolbarListKind::Task),
            FormatCmd::TaskList,
        ),
    ];

    let mut out: Vec<AnyElement> = items
        .into_iter()
        .map(|(suffix, label, shortcut, icon_path, active, cmd)| {
            let owner = entity.clone();
            let id: SharedString = format!("{prefix}-{suffix}").into();
            MenuItem::new(id, label)
                .checkmark(active)
                .selected(active)
                .disabled(disabled)
                .leading_icon(icon_path)
                .leading_icon_size(TOOLBAR_ICON_SIZE)
                .shortcut(shortcut)
                .on_click(move |_, window, cx| {
                    owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, cmd, window, cx);
                    });
                })
                .into_any_element()
        })
        .collect();

    let indent_disabled = is_indent_disabled(snapshot);
    let indent_owner = entity.clone();
    let outdent_owner = entity.clone();
    out.push(Divider::horizontal().my(3.).into_any_element());
    out.push(
        MenuItem::new(SharedString::from(format!("{prefix}-indent")), "增加缩进")
            .checkmark(false)
            .disabled(indent_disabled)
            .leading_icon(icons::INDENT)
            .leading_icon_size(TOOLBAR_ICON_SIZE)
            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatIndent))
            .on_click(move |_, window, cx| {
                indent_owner.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                    apply_editor_format(this, FormatCmd::Indent, window, cx);
                });
            })
            .into_any_element(),
    );
    out.push(
        MenuItem::new(SharedString::from(format!("{prefix}-outdent")), "减少缩进")
            .checkmark(false)
            .disabled(indent_disabled)
            .leading_icon(icons::OUTDENT)
            .leading_icon_size(TOOLBAR_ICON_SIZE)
            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatOutdent))
            .on_click(move |_, window, cx| {
                outdent_owner.update(cx, |this, cx| {
                    this.editor_toolbar.close_menus(cx);
                    apply_editor_format(this, FormatCmd::Outdent, window, cx);
                });
            })
            .into_any_element(),
    );
    out
}

fn render_list_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    entity: &Entity<Workspace>,
    cx: &App,
) -> AnyElement {
    let menu = MenuSurface::new("tb-list-menu")
        .width(196.)
        .padding(5.)
        .elevate(false)
        .children(render_list_menu_items(snapshot, "tb-list-opt", entity, cx));
    wrap_menu_with_dismiss(menu, None, 196., state, "tb-list-menu-anim", entity)
}

fn render_more_menu(
    snapshot: EditorToolbarSnapshot,
    state: &EditorToolbarState,
    collapsed: &[ToolbarButton],
    entity: &Entity<Workspace>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let mut menu = MenuSurface::new("tb-more-menu")
        .width(228.)
        .padding(5.)
        .elevate(false);
    let mut hoisted_submenu: Option<AnyElement> = None;
    let open_left = submenu_opens_left(state, window, PopoverAlign::End, 228., 210.);

    let clear_sub = |entity: &Entity<Workspace>| {
        let owner = entity.clone();
        move |hovered: &bool, _: &mut Window, cx: &mut App| {
            if *hovered {
                owner.update(cx, |this, cx| this.editor_toolbar.set_submenu(None, cx));
            }
        }
    };

    if !collapsed.is_empty() {
        // 按主栏从左到右的自然顺序呈现已折叠按钮。
        let ordered = [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Code,
            ToolbarButton::Link,
            ToolbarButton::Image,
            ToolbarButton::Quote,
            ToolbarButton::List,
        ];
        for btn in ordered.into_iter().filter(|b| collapsed.contains(b)) {
            let disabled = is_button_disabled(btn, snapshot);
            match btn {
                ToolbarButton::Bold => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-bold", "加粗")
                            .checkmark(snapshot.bold)
                            .selected(snapshot.bold)
                            .disabled(disabled)
                            .leading_icon(icons::BOLD)
                            .leading_icon_size(TOOLBAR_ICON_SIZE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatBold))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Bold, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Italic => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-italic", "斜体")
                            .checkmark(snapshot.italic)
                            .selected(snapshot.italic)
                            .disabled(disabled)
                            .leading_icon(icons::ITALIC)
                            .leading_icon_size(TOOLBAR_ICON_SIZE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatItalic))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Italic, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Code => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-code", "代码")
                            .checkmark(snapshot.code)
                            .selected(snapshot.code)
                            .disabled(disabled)
                            .leading_icon(icons::CODE)
                            .leading_icon_size(TOOLBAR_ICON_SIZE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatInlineCode))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Code, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Link => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-link", "超链接")
                            .checkmark(snapshot.link)
                            .selected(snapshot.link)
                            .disabled(disabled)
                            .leading_icon(icons::LINK)
                            .leading_icon_size(TOOLBAR_ICON_SIZE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatInsertLink))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Link, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Image => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-image", "图像")
                            .checkmark(false)
                            .disabled(disabled)
                            .leading_icon(icons::IMAGE)
                            .leading_icon_size(TOOLBAR_ICON_SIZE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::InsertPicture))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    this.import_picture(window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::Quote => {
                    let owner = entity.clone();
                    menu = menu.child(
                        MenuItem::new("tb-more-quote", "引用")
                            .checkmark(snapshot.quote)
                            .selected(snapshot.quote)
                            .disabled(disabled)
                            .leading_icon(icons::QUOTE)
                            .leading_icon_size(TOOLBAR_ICON_SIZE)
                            .shortcut(cx.shortcut_text(ShortcutCommandId::FormatQuote))
                            .on_hover(clear_sub(entity))
                            .on_click(move |_, window, cx| {
                                owner.update(cx, |this, cx| {
                                    this.editor_toolbar.close_menus(cx);
                                    apply_editor_format(this, FormatCmd::Quote, window, cx);
                                });
                            }),
                    );
                }
                ToolbarButton::List => {
                    let sub_open = !disabled
                        && state.open_submenu == Some(ToolbarSubmenu::CollapsedList);
                    let list_active = !disabled && snapshot.list.is_some();
                    let hover_owner = entity.clone();
                    let click_owner = entity.clone();
                    let collapsed_list_fallback =
                        5. + collapsed.len().saturating_sub(1) as f32 * 28.;
                    let row = div()
                        .relative()
                        .child(measure_row_bounds(
                            state.submenu_row_bounds(ToolbarSubmenu::CollapsedList),
                        ))
                        .child(
                            MenuItem::new("tb-more-list", "列表")
                                .checkmark(list_active)
                                .selected(list_active || sub_open)
                                .disabled(disabled)
                                .leading_icon(icons::LIST_BULLET)
                                .leading_icon_size(TOOLBAR_ICON_SIZE)
                                .trailing_icon(icons::CHEVRON_RIGHT)
                                .on_hover(move |hovered, _, cx| {
                                    if *hovered && !disabled {
                                        hover_owner.update(cx, |this, cx| {
                                            this.editor_toolbar
                                                .set_submenu(Some(ToolbarSubmenu::CollapsedList), cx);
                                        });
                                    }
                                })
                                .on_click(move |_, _, cx| {
                                    if !disabled {
                                        click_owner.update(cx, |this, cx| {
                                            let next = (this.editor_toolbar.open_submenu
                                                != Some(ToolbarSubmenu::CollapsedList))
                                            .then_some(ToolbarSubmenu::CollapsedList);
                                            this.editor_toolbar.set_submenu(next, cx);
                                        });
                                    }
                                }),
                        );
                    if sub_open {
                        let sub = MenuSurface::new("tb-collapsed-list-submenu")
                            .width(196.)
                            .padding(5.)
                            .elevate(false)
                            .children(render_list_menu_items(snapshot, "tb-sub-list", entity, cx));
                        hoisted_submenu = Some(wrap_hoisted_submenu(
                            sub,
                            state,
                            ToolbarSubmenu::CollapsedList,
                            228.,
                            open_left,
                            false,
                            collapsed_list_fallback,
                        ));
                    }
                    menu = menu.child(row);
                }
            }
        }
        menu = menu.child(Divider::horizontal().my(3.));
    }

    let inline_disabled = is_inline_submenu_disabled(snapshot);
    let inline_sub_open = !inline_disabled && state.open_submenu == Some(ToolbarSubmenu::InlineFormat);
    let inline_any_active = snapshot.underline
        || snapshot.strike
        || snapshot.highlight
        || snapshot.superscript
        || snapshot.subscript;
    let inline_hover_owner = entity.clone();
    let inline_click_owner = entity.clone();
    let collapsed_section_h = if collapsed.is_empty() {
        0.0
    } else {
        collapsed.len() as f32 * 28.0 + 7.0
    };
    let inline_row = {
        let row = div()
            .relative()
            .child(measure_row_bounds(
                state.submenu_row_bounds(ToolbarSubmenu::InlineFormat),
            ))
            .child(
                MenuItem::new("tb-more-inline", "行内格式")
                    .checkmark(false)
                    .selected(inline_any_active || inline_sub_open)
                    .disabled(inline_disabled)
                    .trailing_icon(icons::CHEVRON_RIGHT)
                    .on_hover(move |hovered, _, cx| {
                        if *hovered && !inline_disabled {
                            inline_hover_owner.update(cx, |this, cx| {
                                this.editor_toolbar
                                    .set_submenu(Some(ToolbarSubmenu::InlineFormat), cx);
                            });
                        }
                    })
                    .on_click(move |_, _, cx| {
                        if !inline_disabled {
                            inline_click_owner.update(cx, |this, cx| {
                                let next = (this.editor_toolbar.open_submenu
                                    != Some(ToolbarSubmenu::InlineFormat))
                                .then_some(ToolbarSubmenu::InlineFormat);
                                this.editor_toolbar.set_submenu(next, cx);
                            });
                        }
                    }),
            );
        if inline_sub_open {
            let items = [
                (
                    "tb-sub-underline",
                    "下划线",
                    cx.shortcut_text(ShortcutCommandId::FormatUnderline),
                    snapshot.underline,
                    FormatCmd::Underline,
                ),
                (
                    "tb-sub-strike",
                    "删除线",
                    cx.shortcut_text(ShortcutCommandId::FormatStrike),
                    snapshot.strike,
                    FormatCmd::Strike,
                ),
                (
                    "tb-sub-highlight",
                    "高亮",
                    SharedString::default(),
                    snapshot.highlight,
                    FormatCmd::Highlight,
                ),
                (
                    "tb-sub-superscript",
                    "上标",
                    SharedString::default(),
                    snapshot.superscript,
                    FormatCmd::Superscript,
                ),
                (
                    "tb-sub-subscript",
                    "下标",
                    SharedString::default(),
                    snapshot.subscript,
                    FormatCmd::Subscript,
                ),
            ];
            let mut sub = MenuSurface::new("tb-inline-format-submenu")
                .width(204.)
                .padding(5.)
                .elevate(false);
            for (id, label, shortcut, checked, cmd) in items {
                let owner = entity.clone();
                sub = sub.child(
                    MenuItem::new(id, label)
                        .checkmark(checked)
                        .selected(checked)
                        .shortcut(shortcut)
                        .on_click(move |_, window, cx| {
                            owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, cmd, window, cx);
                            });
                        }),
                );
            }
            hoisted_submenu = Some(wrap_hoisted_submenu(
                sub,
                state,
                ToolbarSubmenu::InlineFormat,
                228.,
                open_left,
                false,
                5. + collapsed_section_h,
            ));
        }
        row
    };

    let insert_disabled = snapshot.readonly;
    let insert_sub_open = !insert_disabled && state.open_submenu == Some(ToolbarSubmenu::Insert);
    let insert_hover_owner = entity.clone();
    let insert_click_owner = entity.clone();
    let insert_row = {
        let def_disabled = is_insert_def_disabled(snapshot);
        let block_disabled = is_insert_block_disabled(snapshot);
        let footnote_owner = entity.clone();
        let link_ref_owner = entity.clone();
        let toc_owner = entity.clone();
        let fm_owner = entity.clone();
        let row = div()
            .relative()
            .child(measure_row_bounds(
                state.submenu_row_bounds(ToolbarSubmenu::Insert),
            ))
            .child(
                MenuItem::new("tb-more-insert", "插入")
                    .checkmark(false)
                    .selected(insert_sub_open)
                    .disabled(insert_disabled)
                    .trailing_icon(icons::CHEVRON_RIGHT)
                    .on_hover(move |hovered, _, cx| {
                        if *hovered && !insert_disabled {
                            insert_hover_owner.update(cx, |this, cx| {
                                this.editor_toolbar
                                    .set_submenu(Some(ToolbarSubmenu::Insert), cx);
                            });
                        }
                    })
                    .on_click(move |_, _, cx| {
                        if !insert_disabled {
                            insert_click_owner.update(cx, |this, cx| {
                                let next = (this.editor_toolbar.open_submenu
                                    != Some(ToolbarSubmenu::Insert))
                                .then_some(ToolbarSubmenu::Insert);
                                this.editor_toolbar.set_submenu(next, cx);
                            });
                        }
                    }),
            );
        if insert_sub_open {
            let sub = MenuSurface::new("tb-insert-submenu")
                .width(204.)
                .padding(5.)
                .elevate(false)
                .child(
                    MenuItem::new("tb-sub-footnote", "脚注")
                        .disabled(is_insert_footnote_disabled(snapshot))
                        .on_click(move |_, window, cx| {
                            footnote_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, FormatCmd::InsertFootnote, window, cx);
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-link-ref", "链接引用")
                        .disabled(def_disabled)
                        .on_click(move |_, window, cx| {
                            link_ref_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(
                                    this,
                                    FormatCmd::InsertLinkReference,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-toc", "内容目录")
                        .disabled(block_disabled)
                        .on_click(move |_, window, cx| {
                            toc_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                apply_editor_format(this, FormatCmd::InsertToc, window, cx);
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-front-matter", "YAML Front Matter")
                        .disabled(block_disabled)
                        .on_click(move |_, window, cx| {
                            fm_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| ed.insert_front_matter(window, cx));
                                }
                            });
                        }),
                );
            hoisted_submenu = Some(wrap_hoisted_submenu(
                sub,
                state,
                ToolbarSubmenu::Insert,
                228.,
                open_left,
                false,
                5. + collapsed_section_h + 28.,
            ));
        }
        row
    };

    let para_before_owner = entity.clone();
    let para_after_owner = entity.clone();
    let cut_owner = entity.clone();
    let copy_owner = entity.clone();
    let paste_owner = entity.clone();
    let copy_paste_hover_owner = entity.clone();
    let copy_paste_click_owner = entity.clone();
    let clear_owner = entity.clone();
    let delete_owner = entity.clone();
    let hide_owner = entity.clone();

    let copy_paste_sub_open = state.open_submenu == Some(ToolbarSubmenu::CopyPasteAs);
    let copy_paste_row = {
        let copy_md_owner = entity.clone();
        let copy_html_owner = entity.clone();
        let copy_simple_owner = entity.clone();
        let copy_plain_owner = entity.clone();
        let paste_plain_owner = entity.clone();
        let row = div()
            .relative()
            .child(measure_row_bounds(
                state.submenu_row_bounds(ToolbarSubmenu::CopyPasteAs),
            ))
            .child(
                MenuItem::new("tb-more-copy-paste-as", "复制／粘贴为…")
                    .checkmark(false)
                    .selected(copy_paste_sub_open)
                    .trailing_icon(icons::CHEVRON_RIGHT)
                    .on_hover(move |hovered, _, cx| {
                        if *hovered {
                            copy_paste_hover_owner.update(cx, |this, cx| {
                                this.editor_toolbar
                                    .set_submenu(Some(ToolbarSubmenu::CopyPasteAs), cx);
                            });
                        }
                    })
                    .on_click(move |_, _, cx| {
                        copy_paste_click_owner.update(cx, |this, cx| {
                            let next = (this.editor_toolbar.open_submenu
                                != Some(ToolbarSubmenu::CopyPasteAs))
                            .then_some(ToolbarSubmenu::CopyPasteAs);
                            this.editor_toolbar.set_submenu(next, cx);
                        });
                    }),
            );
        if copy_paste_sub_open {
            let sub = MenuSurface::new("tb-copy-paste-as-submenu")
                .width(210.)
                .padding(5.)
                .elevate(false)
                .child(
                    MenuItem::new("tb-sub-copy-md", "复制为 Markdown")
                        .on_click(move |_, window, cx| {
                            copy_md_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| ed.copy_as_markdown_cmd(window, cx));
                                }
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-copy-html", "复制为 HTML 代码")
                        .on_click(move |_, window, cx| {
                            copy_html_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| ed.copy_as_html_cmd(window, cx));
                                }
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-copy-simple", "复制内容并简化格式")
                        .on_click(move |_, window, cx| {
                            copy_simple_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| {
                                        ed.copy_without_theme_styling_cmd(window, cx);
                                    });
                                }
                            });
                        }),
                )
                .child(
                    MenuItem::new("tb-sub-copy-plain", "复制为纯文本")
                        .shortcut(cx.shortcut_text(ShortcutCommandId::EditCopyPlain))
                        .on_click(move |_, window, cx| {
                            copy_plain_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| ed.copy_plain_cmd(window, cx));
                                }
                            });
                        }),
                )
                .child(Divider::horizontal().my(3.))
                .child(
                    MenuItem::new("tb-sub-paste-plain", "粘贴为纯文本")
                        .disabled(snapshot.readonly)
                        .on_click(move |_, window, cx| {
                            paste_plain_owner.update(cx, |this, cx| {
                                this.editor_toolbar.close_menus(cx);
                                if let Some(ed) = this.active_editor() {
                                    ed.update(cx, |ed, cx| ed.paste_as_plain_cmd(window, cx));
                                }
                            });
                        }),
                );
            hoisted_submenu = Some(wrap_hoisted_submenu(
                sub,
                state,
                ToolbarSubmenu::CopyPasteAs,
                228.,
                open_left,
                true,
                103.,
            ));
        }
        row
    };

    menu = menu
        .child(inline_row)
        .child(insert_row)
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-para-before", "在上方插入段落")
                .checkmark(false)
                .disabled(is_insert_block_disabled(snapshot))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    para_before_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::InsertParagraphBefore, window, cx);
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-para-after", "在下方插入段落")
                .checkmark(false)
                .disabled(snapshot.readonly)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    para_after_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::InsertParagraphAfter, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-cut", "剪切")
                .checkmark(false)
                .disabled(is_cut_disabled(snapshot))
                .leading_icon(icons::CUT)
                .leading_icon_size(TOOLBAR_ICON_SIZE)
                .shortcut(cx.shortcut_text(ShortcutCommandId::EditCut))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    cut_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        if let Some(ed) = this.active_editor() {
                            ed.update(cx, |ed, cx| ed.cut_selection_cmd(window, cx));
                        }
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-copy", "复制")
                .checkmark(false)
                .disabled(is_copy_disabled(snapshot))
                .leading_icon(icons::COPY)
                .leading_icon_size(TOOLBAR_ICON_SIZE)
                .shortcut(cx.shortcut_text(ShortcutCommandId::EditCopy))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    copy_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        if let Some(ed) = this.active_editor() {
                            ed.update(cx, |ed, cx| ed.copy_selection_cmd(window, cx));
                        }
                    });
                }),
        )
        .child(
            MenuItem::new("tb-more-paste", "粘贴")
                .checkmark(false)
                .disabled(snapshot.readonly)
                .leading_icon(icons::PASTE)
                .leading_icon_size(TOOLBAR_ICON_SIZE)
                .shortcut(cx.shortcut_text(ShortcutCommandId::EditPaste))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    paste_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        if let Some(ed) = this.active_editor() {
                            ed.update(cx, |ed, cx| ed.paste_clipboard_cmd(window, cx));
                        }
                    });
                }),
        )
        .child(copy_paste_row)
        .child(
            MenuItem::new("tb-more-clear-format", "清除样式")
                .checkmark(false)
                .disabled(snapshot.readonly || snapshot.inline_disabled)
                .shortcut(cx.shortcut_text(ShortcutCommandId::FormatClearFormat))
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    clear_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::ClearFormat, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-delete-block", "删除块")
                .checkmark(false)
                .disabled(snapshot.readonly)
                .leading_icon(icons::TRASH)
                .leading_icon_size(TOOLBAR_ICON_SIZE)
                .danger(true)
                .on_hover(clear_sub(entity))
                .on_click(move |_, window, cx| {
                    delete_owner.update(cx, |this, cx| {
                        this.editor_toolbar.close_menus(cx);
                        apply_editor_format(this, FormatCmd::DeleteBlock, window, cx);
                    });
                }),
        )
        .child(Divider::horizontal().my(3.))
        .child(
            MenuItem::new("tb-more-hide", "隐藏工具栏")
                .checkmark(false)
                .on_hover(clear_sub(entity))
                .on_click(move |_, _, cx| {
                    hide_owner.update(cx, |this, cx| {
                        this.editor_toolbar.enter_hint_mode(cx);
                    });
                }),
        );

    wrap_menu_with_dismiss(
        menu,
        hoisted_submenu,
        228.,
        state,
        "tb-more-menu-anim",
        entity,
    )
}

fn apply_editor_format(
    ws: &mut Workspace,
    cmd: FormatCmd,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(ed) = ws.active_editor() {
        ed.update(cx, |ed, cx| ed.apply_toolbar_format(cmd, window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_layout_shows_all_buttons_with_clean_dividers() {
        let layout = compute_toolbar_layout(1000.0);
        assert!(layout.collapsed.is_empty());
        assert_eq!(layout.visible.first(), Some(&BarEntry::BlockStyle));
        assert_eq!(layout.visible.last(), Some(&BarEntry::More));
        for pair in layout.visible.windows(2) {
            assert!(
                !(pair[0] == BarEntry::Divider && pair[1] == BarEntry::Divider),
                "不应出现连续分隔线: {:?}",
                layout.visible
            );
        }
    }

    #[test]
    fn narrow_layout_collapses_in_exact_typora_priority_order() {
        let mut widths: [f32; 8] = [440.0, 390.0, 360.0, 325.0, 295.0, 260.0, 225.0, 180.0];
        widths.sort_by(|a, b| b.total_cmp(a));
        let mut prev_len = 0;
        for w in widths {
            let layout = compute_toolbar_layout(w);
            assert!(layout.collapsed.len() >= prev_len);
            prev_len = layout.collapsed.len();
            // 任何时刻折叠列表都必须是 COLLAPSE_ORDER 的严格前缀。
            assert_eq!(layout.collapsed.as_slice(), &COLLAPSE_ORDER[..prev_len]);
            // 分隔线清洗：首尾与相邻位置绝不能有多余分隔线。
            assert_ne!(layout.visible.first(), Some(&BarEntry::Divider));
            assert_ne!(layout.visible.last(), Some(&BarEntry::Divider));
            for pair in layout.visible.windows(2) {
                assert!(!(pair[0] == BarEntry::Divider && pair[1] == BarEntry::Divider));
            }
        }
        // 最窄时 7 个按钮全部折叠进更多菜单，仅保留块样式、分隔线、更多。
        let min_layout = compute_toolbar_layout(160.0);
        assert_eq!(min_layout.collapsed, COLLAPSE_ORDER);
        assert_eq!(
            min_layout.visible,
            vec![BarEntry::BlockStyle, BarEntry::Divider, BarEntry::More]
        );
    }

    #[test]
    fn context_disables_buttons_in_literal_blocks_and_tables() {
        let normal = EditorToolbarSnapshot::default();
        assert!(!is_button_disabled(ToolbarButton::Bold, normal));
        assert!(!is_button_disabled(ToolbarButton::Quote, normal));
        assert!(!is_button_disabled(ToolbarButton::List, normal));

        let in_code = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Code,
            inline_disabled: true,
            block_disabled: true,
            ..Default::default()
        };
        for btn in [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Code,
            ToolbarButton::Link,
            ToolbarButton::Image,
            ToolbarButton::Quote,
            ToolbarButton::List,
        ] {
            assert!(is_button_disabled(btn, in_code), "{btn:?} 在代码块内应禁用");
        }

        let in_table = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Table,
            in_table: true,
            block_disabled: true,
            ..Default::default()
        };
        assert!(!is_button_disabled(ToolbarButton::Bold, in_table));
        assert!(!is_button_disabled(ToolbarButton::Link, in_table));
        assert!(is_button_disabled(ToolbarButton::Quote, in_table));
        assert!(is_button_disabled(ToolbarButton::List, in_table));

        let readonly = EditorToolbarSnapshot {
            readonly: true,
            ..Default::default()
        };
        for btn in [
            ToolbarButton::Bold,
            ToolbarButton::Italic,
            ToolbarButton::Code,
            ToolbarButton::Link,
            ToolbarButton::Image,
            ToolbarButton::Quote,
            ToolbarButton::List,
        ] {
            assert!(is_button_disabled(btn, readonly), "{btn:?} 在只读模式下应禁用");
        }
    }

    #[test]
    fn dismiss_hit_test_respects_bar_menu_and_submenu_bounds() {
        use gpui::{point, size};

        let bar = Bounds::new(point(px(300.), px(660.)), size(px(360.), px(34.)));
        let menu = Bounds::new(point(px(300.), px(360.)), size(px(214.), px(292.)));
        let submenu = Bounds::new(point(px(514.), px(480.)), size(px(170.), px(150.)));

        // 点击工具栏、主菜单、二级子菜单内均不应触发外部关闭。
        assert!(!should_dismiss_menu(point(px(450.), px(675.)), bar, menu, submenu));
        assert!(!should_dismiss_menu(point(px(480.), px(420.)), bar, menu, submenu));
        assert!(!should_dismiss_menu(point(px(560.), px(520.)), bar, menu, submenu));

        // 点击三者之外的正文区域触发关闭。
        assert!(should_dismiss_menu(point(px(120.), px(200.)), bar, menu, submenu));

        // 清零后的默认空边界不应误判命中 (0, 0)。
        assert!(should_dismiss_menu(
            point(px(0.), px(0.)),
            Bounds::default(),
            Bounds::default(),
            Bounds::default(),
        ));
    }

    #[test]
    fn submenu_direction_uses_measured_menu_right_and_align_fallback() {
        use gpui::{point, size};

        let bar = Bounds::new(point(px(360.), px(660.)), size(px(360.), px(34.)));
        // 实测 menu_bounds 优先于 bar_bounds 估算。
        let measured_near_right = Bounds::new(point(px(560.), px(360.)), size(px(228.), px(280.)));
        assert!(submenu_opens_left_from(
            measured_near_right,
            bar,
            900.0,
            PopoverAlign::End,
            228.0,
            210.0,
        ));
        assert!(!submenu_opens_left_from(
            measured_near_right,
            bar,
            1100.0,
            PopoverAlign::End,
            228.0,
            210.0,
        ));

        // 首帧未测量时：End 对齐基于 bar.right()，Start 对齐基于 bar.left() + menu_w。
        let empty = Bounds::default();
        // bar.right() = 720, 720 + 210 + 16 = 946 > 900 -> 向左弹。
        assert!(submenu_opens_left_from(
            empty,
            bar,
            900.0,
            PopoverAlign::End,
            228.0,
            210.0,
        ));
        // bar.left() + 214 = 574, 574 + 168 + 16 = 758 <= 900 -> 向右弹。
        assert!(!submenu_opens_left_from(
            empty,
            bar,
            900.0,
            PopoverAlign::Start,
            214.0,
            168.0,
        ));
    }

    #[test]
    fn submenu_anchor_offset_uses_measured_row_bounds_and_fallback() {
        use gpui::{point, size};

        let menu = Bounds::new(point(px(300.), px(200.)), size(px(214.), px(360.)));
        let alert_row = Bounds::new(point(px(305.), px(499.)), size(px(204.), px(28.)));
        // menu.bottom() = 560, alert_row.bottom() = 527 -> 偏移 33px。
        assert_eq!(submenu_anchor_offset(menu, alert_row, true, 99.), 33.);

        let insert_row = Bounds::new(point(px(305.), px(233.)), size(px(204.), px(28.)));
        // insert_row.top() = 233, menu.top() = 200 -> 偏移 33px。
        assert_eq!(submenu_anchor_offset(menu, insert_row, false, 99.), 33.);

        // 未测量时回退到估算偏移。
        assert_eq!(
            submenu_anchor_offset(Bounds::default(), alert_row, true, 33.),
            33.
        );
        assert_eq!(
            submenu_anchor_offset(menu, Bounds::default(), false, 47.),
            47.
        );
    }

    #[test]
    fn extended_menu_disable_rules_respect_context_flags() {
        let normal = EditorToolbarSnapshot {
            can_cut: true,
            ..Default::default()
        };
        assert!(!is_heading_shift_disabled(normal));
        assert!(is_indent_disabled(normal));
        assert!(!is_inline_submenu_disabled(normal));
        assert!(!is_insert_def_disabled(normal));
        assert!(!is_insert_block_disabled(normal));
        assert!(!is_cut_disabled(normal));

        // 列表与引用内允许增加/减少缩进；表格与只读模式下禁用。
        let in_list = EditorToolbarSnapshot {
            list: Some(ToolbarListKind::Unordered),
            ..Default::default()
        };
        let in_quote = EditorToolbarSnapshot {
            quote: true,
            ..Default::default()
        };
        assert!(!is_indent_disabled(in_list));
        assert!(!is_indent_disabled(in_quote));

        let in_table = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Table,
            in_table: true,
            block_disabled: true,
            quote: true,
            list: Some(ToolbarListKind::Unordered),
            ..Default::default()
        };
        assert!(is_heading_shift_disabled(in_table));
        assert!(is_indent_disabled(in_table));

        // Front Matter 禁用行内插入、脚注/链接引用、内容目录、段落、表格/代码/公式与上方插入段落。
        let in_fm = EditorToolbarSnapshot {
            in_front_matter: true,
            inline_disabled: true,
            block_disabled: true,
            ..Default::default()
        };
        assert!(is_inline_submenu_disabled(in_fm));
        assert!(is_insert_def_disabled(in_fm));
        assert!(is_insert_footnote_disabled(in_fm));
        assert!(is_insert_block_disabled(in_fm));
        assert!(is_heading_disabled(in_fm));
        assert!(is_heading_shift_disabled(in_fm));
        assert!(is_paragraph_disabled(in_fm));
        assert!(is_code_fence_disabled(in_fm));

        // 脚注或链接定义块禁用脚注、链接引用与标题/升降级，但允许内容目录与 Front Matter。
        let in_def = EditorToolbarSnapshot {
            in_footnote_or_link_def: true,
            ..Default::default()
        };
        assert!(is_insert_def_disabled(in_def));
        assert!(is_insert_footnote_disabled(in_def));
        assert!(!is_insert_block_disabled(in_def));
        assert!(is_heading_disabled(in_def));
        assert!(is_heading_shift_disabled(in_def));

        // 水平分割线禁用段落切换；缩进代码块禁用代码块切换。
        let in_hr = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Rule,
            in_hr: true,
            inline_disabled: true,
            block_disabled: true,
            ..Default::default()
        };
        assert!(is_paragraph_disabled(in_hr));
        assert!(is_insert_footnote_disabled(in_hr));
        let in_indented = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Code,
            in_indented_code: true,
            inline_disabled: true,
            block_disabled: true,
            ..Default::default()
        };
        assert!(is_code_fence_disabled(in_indented));

        // 复制仅在 can_copy 为 true 时启用。
        assert!(is_copy_disabled(EditorToolbarSnapshot::default()));
        assert!(!is_copy_disabled(EditorToolbarSnapshot {
            can_copy: true,
            ..Default::default()
        }));

        // 剪切直接由 snapshot.can_cut 决定（只读或无选区且非整行剪切时禁用）。
        assert!(is_cut_disabled(EditorToolbarSnapshot::default()));
        assert!(!is_cut_disabled(EditorToolbarSnapshot {
            can_cut: true,
            ..Default::default()
        }));
    }

    #[test]
    fn toolbar_animation_settles_first_frame_morphs_width_and_handles_visibility() {
        let t0 = Instant::now();
        let mut state = EditorToolbarState::default();
        let paragraph = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Paragraph,
            ..Default::default()
        };

        // 首帧静默落位，不从 0 弹开。
        state.sync_targets(true, paragraph, 62.0, 310.0, t0);
        assert!(state.should_render());
        assert!(!state.advance(t0));
        assert_eq!(state.block_w.value(), 62.0);
        assert_eq!(state.pill_w.value(), 310.0);
        assert_eq!(state.visibility.value(), 1.0);
        assert!(state.prev_block_label.is_none());

        // 切换至「水平分割线」与加粗激活：宽度与标签过渡同时平滑启动。
        let t1 = t0 + Duration::from_millis(20);
        let rule = EditorToolbarSnapshot {
            block: ToolbarBlockKind::Rule,
            bold: true,
            ..Default::default()
        };
        state.sync_targets(true, rule, 100.0, 348.0, t1);
        assert_eq!(state.prev_block_label, Some("段落"));
        assert!(state.advance(t1 + Duration::from_millis(80)));
        assert!(state.block_w.value() > 62.0 && state.block_w.value() < 100.0);
        assert!(state.pill_w.value() > 310.0 && state.pill_w.value() < 348.0);
        let bold_mid = state.active_progress(KEY_BOLD, true);
        assert!(bold_mid > 0.0 && bold_mid < 1.0);

        // 中途反向切回段落：从当前插值宽度平滑折返，无跳变。
        let t2 = t1 + Duration::from_millis(80);
        let mid_w = state.pill_w.value();
        state.sync_targets(true, paragraph, 62.0, 310.0, t2);
        assert!((state.pill_w.value() - mid_w).abs() < 1e-4);
        assert!(!state.advance(t2 + Duration::from_millis(300)));
        assert_eq!(state.block_w.value(), 62.0);
        assert_eq!(state.pill_w.value(), 310.0);
        assert!(state.prev_block_label.is_none());

        // 展开块样式菜单驱动箭头旋转。
        let t3 = t2 + Duration::from_millis(320);
        state.open_menu = Some(ToolbarMenu::BlockStyle);
        state.sync_targets(true, paragraph, 62.0, 310.0, t3);
        assert!(state.advance(t3 + Duration::from_millis(60)));
        assert!(state.block_chevron_t.value() > 0.0 && state.block_chevron_t.value() < 1.0);
        assert!(!state.advance(t3 + Duration::from_millis(250)));
        assert_eq!(state.block_chevron_t.value(), 1.0);

        // 隐藏工具栏：滑出动画期间继续渲染，收敛后安全卸载并重置布局初始化标记。
        let t4 = t3 + Duration::from_millis(260);
        state.open_menu = None;
        state.sync_targets(false, paragraph, 62.0, 310.0, t4);
        assert!(state.should_render());
        assert!(state.advance(t4 + Duration::from_millis(70)));
        assert!(state.visibility.value() > 0.0 && state.visibility.value() < 1.0);
        assert!(!state.advance(t4 + Duration::from_millis(280)));
        assert!(!state.should_render());
        assert!(!state.layout_initialized);
    }
}
