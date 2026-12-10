use std::{
    collections::{HashMap, hash_map::Entry},
    time::Instant,
};

use gpui::{prelude::*, *};
use pumice_storage::{
    ImageMode, LibraryFilterMode, TreeFilterMode, validate_glob_patterns,
};

use crate::{
    anim,
    field::Field,
    icons,
    sidebar::Tween,
    theme::{self, Theme, metrics},
    workspace::{Workspace, hover_fade, hover_setter},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    #[default]
    File,
    Image,
    Markdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterTarget {
    Tree,
    Library,
}

pub struct GlobModalState {
    pub target: FilterTarget,
    pub fields: Vec<Entity<Field>>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct SettingsUiState {
    pub active_section: SettingsSection,
    pub dropdown_open: Option<FilterTarget>,
    pub glob_modal: Option<GlobModalState>,
    /// 开关的缓动进度；随 Workspace 存活，切分组与重开设置页都不重置。
    switch_tweens: HashMap<&'static str, Tween>,
}

impl SettingsUiState {
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Workspace>) {
        if let Some(modal) = &self.glob_modal {
            for field in &modal.fields {
                field.update(cx, |f, cx| f.set_theme(theme, cx));
            }
        }
    }

    /// 读取当前进度；没有记录时直接落位到目标值，避免首次渲染回放动画。
    pub(crate) fn switch_progress(&self, id: &'static str, on: bool) -> f32 {
        self.switch_tweens
            .get(id)
            .map_or(if on { 1. } else { 0. }, Tween::value)
    }

    pub(crate) fn set_switch(
        &mut self,
        id: &'static str,
        on: bool,
        now: Instant,
        instant: bool,
    ) {
        // `on` 是点击前的状态，目标必须取反；否则首次点击会直接落位到原状态。
        let target = if on { 0. } else { 1. };
        match self.switch_tweens.entry(id) {
            Entry::Occupied(mut entry) => entry.get_mut().set_target(target, now, instant),
            Entry::Vacant(entry) => {
                let mut tween = Tween::settled(if on { 1. } else { 0. }, anim::HOVER);
                tween.set_target(target, now, instant);
                entry.insert(tween);
            }
        }
    }

    /// 推进全部开关缓动，返回是否仍有动画在跑。
    pub(crate) fn advance_switches(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.switch_tweens.values_mut() {
            running |= tween.advance(now);
        }
        running
    }
}

/// 过滤选择器触发器高度。锚点矩形依赖它，改动时要与触发器保持一致。
const FILTER_TRIGGER_H: f32 = 32.;

/// 设置页下拉浮层锚点：使用 deferred 层绘制，既不受 `#settings-scroll` 的裁剪，
/// 也不受卡片内后续兄弟节点的绘制顺序影响；锚点节点与触发器矩形重合，
/// 因此菜单宽度天然对齐触发器，下方空间不足时向上翻转。
struct SettingsDropdownPin {
    child: Option<AnyElement>,
}

impl SettingsDropdownPin {
    fn new(child: impl IntoElement) -> Self {
        Self {
            child: Some(child.into_any_element()),
        }
    }
}

impl Element for SettingsDropdownPin {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout = self.child.as_mut().unwrap().request_layout(window, cx);
        // 左右贴边 + 固定高度 = 与触发器完全重合的锚点矩形：宽度不需要额外测量。
        let style = Style {
            position: Position::Absolute,
            inset: Edges {
                top: px(0.).into(),
                bottom: Length::Auto,
                left: px(0.).into(),
                right: px(0.).into(),
            },
            size: Size {
                width: Length::Auto,
                height: px(FILTER_TRIGGER_H).into(),
            },
            ..Style::default()
        };
        let layout_id = window.request_layout(style, [child_layout], cx);
        (layout_id, child_layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let child_bounds = window.layout_bounds(*child_layout);
        let viewport = window.viewport_size();
        // 设置页没有状态栏，底部只留一点余量；顶部要让开标题栏。
        let top_limit = px(metrics::TITLEBAR_H + 8.);
        let bottom_limit = (viewport.height - px(8.)).max(top_limit);
        let right_limit = (viewport.width - px(10.)).max(px(10.));
        let gap = px(4.);

        let mut desired_x = bounds.origin.x;
        if desired_x + child_bounds.size.width > right_limit {
            desired_x = (right_limit - child_bounds.size.width).max(px(8.));
        }

        let mut desired_y = bounds.origin.y + bounds.size.height + gap;
        if desired_y + child_bounds.size.height > bottom_limit {
            // 展开后被视口底部截断时翻到触发器上方。
            desired_y = bounds.origin.y - child_bounds.size.height - gap;
        }
        if desired_y < top_limit {
            desired_y = top_limit;
        }
        if desired_y + child_bounds.size.height > bottom_limit {
            desired_y = (bottom_limit - child_bounds.size.height).max(top_limit);
        }

        let offset = point(desired_x.round(), desired_y.round());
        window.defer_draw(
            child,
            offset - child_bounds.origin + window.element_offset(),
            2,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

impl IntoElement for SettingsDropdownPin {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Workspace {
    pub(crate) fn open_glob_modal(
        &mut self,
        target: FilterTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme = self.theme;
        let patterns = match target {
            FilterTarget::Tree => &self.settings.sidebar.tree_filter_patterns,
            FilterTarget::Library => &self.settings.sidebar.library_filter_patterns,
        };
        let mut fields: Vec<Entity<Field>> = patterns
            .iter()
            .map(|pat| {
                cx.new(|cx| {
                    Field::new_mono(pat, theme, cx)
                        .placeholder("*.csv 或 !**/draft-*.md")
                        .compact()
                })
            })
            .collect();
        if fields.is_empty() {
            fields.push(cx.new(|cx| {
                Field::new_mono("", theme, cx)
                    .placeholder("*.csv 或 !**/draft-*.md")
                    .compact()
            }));
        }
        if let Some(first) = fields.first() {
            first.read(cx).focus().focus(window);
        }
        self.settings_ui.dropdown_open = None;
        self.settings_ui.glob_modal = Some(GlobModalState {
            target,
            fields,
            error: None,
        });
        cx.notify();
    }

    fn add_glob_rule_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = self.theme;
        let Some(modal) = &mut self.settings_ui.glob_modal else {
            return;
        };
        let field = cx.new(|cx| {
            Field::new_mono("", theme, cx)
                .placeholder("*.csv 或 !**/draft-*.md")
                .compact()
        });
        field.read(cx).focus().focus(window);
        modal.fields.push(field);
        modal.error = None;
        cx.notify();
    }

    fn remove_glob_rule_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.settings_ui.glob_modal else {
            return;
        };
        if index < modal.fields.len() {
            modal.fields.remove(index);
            modal.error = None;
        }
        cx.notify();
    }

    fn save_glob_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = &self.settings_ui.glob_modal else {
            return;
        };
        let target = modal.target;
        let patterns: Vec<String> = modal
            .fields
            .iter()
            .map(|f| f.read(cx).text().trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if let Err(err) = validate_glob_patterns(&patterns) {
            if let Some(modal) = &mut self.settings_ui.glob_modal {
                modal.error = Some(format!("{err:#}"));
            }
            cx.notify();
            return;
        }
        match target {
            FilterTarget::Tree => {
                self.settings.sidebar.tree_filter_patterns = patterns;
            }
            FilterTarget::Library => {
                self.settings.sidebar.library_filter_patterns = patterns;
            }
        }
        self.settings_ui.glob_modal = None;
        self.persist_settings(cx);
        self.refresh_sidebar(cx);
        let _ = window;
        cx.notify();
    }

    pub(crate) fn close_glob_modal(&mut self, cx: &mut Context<Self>) {
        self.settings_ui.glob_modal = None;
        cx.notify();
    }

    pub(crate) fn settings_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let section = self.settings_ui.active_section;

        let nav_item = |target: SettingsSection, icon: &'static str, label: &'static str| {
            let active = section == target;
            let key: SharedString = format!("settings-nav:{label}").into();
            let hovered = self.is_hovered(&key);
            div()
                .id(key.clone())
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(32.))
                .px(px(10.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(13.))
                .when(active, |el| {
                    el.bg(theme.selected)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                })
                .when(!active, |el| {
                    el.text_color(if hovered { theme.text } else { theme.text_2 })
                        .when(hovered, |el| el.bg(theme.hover))
                })
                .on_hover(cx.listener(hover_setter(key)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings_ui.active_section = target;
                    this.settings_ui.dropdown_open = None;
                    cx.notify();
                }))
                .child(icons::icon(
                    icon,
                    14.,
                    if active { theme.accent } else { theme.text_3 },
                ))
                .child(label)
        };

        let nav = div()
            .w(px(184.))
            .flex_shrink_0()
            .h_full()
            .p(px(14.))
            .bg(theme.panel_bg)
            .border_r_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .px(px(10.))
                    .pb(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_3)
                    .child("分组"),
            )
            .child(nav_item(SettingsSection::File, icons::FOLDER, "文件"))
            .child(nav_item(SettingsSection::Image, icons::FILE, "图片"))
            .child(nav_item(SettingsSection::Markdown, icons::MODE, "Markdown"));

        let content = match section {
            SettingsSection::File => self.file_settings_panel(cx),
            SettingsSection::Image => self.image_settings_panel(cx),
            SettingsSection::Markdown => self.markdown_settings_panel(cx),
        };

        let page = div()
            .id("settings-container")
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .bg(theme.window_bg)
            .text_color(theme.text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.settings_ui.dropdown_open.is_some() {
                        this.settings_ui.dropdown_open = None;
                        cx.notify();
                    }
                }),
            )
            .child(nav)
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .h_full()
                    .overflow_y_scroll()
                    .child(content),
            );

        let generation = self.settings_gen;
        page.with_animation(
            ("settings-page", generation),
            anim::eased(anim::PAGE),
            move |el, delta| el.mt(px(8. * (1. - delta))).opacity(delta),
        )
    }

    fn file_settings_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let show_hidden = self.settings.sidebar.show_hidden_files;
        let tree_mode = self.settings.sidebar.tree_filter_mode;
        let lib_mode = self.settings.sidebar.library_filter_mode;

        let hidden_switch = self.switch_row(
            "show-hidden-switch",
            "显示隐藏的文件夹 / 文件",
            "包含名称以 \".\" 开头或带有 Windows 隐藏属性的项目。",
            show_hidden,
            false,
            cx,
            |this, _, cx| {
                this.settings.sidebar.show_hidden_files = !this.settings.sidebar.show_hidden_files;
                this.persist_settings(cx);
                this.refresh_sidebar(cx);
                cx.notify();
            },
        );

        let tree_label = tree_filter_label(tree_mode);
        let lib_label = library_filter_label(lib_mode);

        let tree_row = self.filter_selector_row(
            FilterTarget::Tree,
            "文件树",
            tree_label,
            tree_mode == TreeFilterMode::Custom,
            cx,
        );
        let lib_row = self.filter_selector_row(
            FilterTarget::Library,
            "文件库",
            lib_label,
            lib_mode == LibraryFilterMode::Custom,
            cx,
        );

        let filter_card = self.section_card(vec![
            hidden_switch.into_any_element(),
            div().h(px(1.)).mx(px(8.)).bg(theme.border).into_any_element(),
            tree_row,
            div().h(px(1.)).mx(px(8.)).bg(theme.border).into_any_element(),
            lib_row,
        ]);

        div()
            .max_w(px(648.))
            .mx_auto()
            .px(px(32.))
            .pt(px(40.))
            .pb(px(72.))
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("文件树 / 文件库"),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(theme.text_3)
                            .child("选择文件树和文件库中显示哪些文件。"),
                    ),
            )
            .child(filter_card)
            .into_any_element()
    }

    fn markdown_settings_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let md = self.settings.markdown;

        let highlight_switch = self.switch_row(
            "md-highlight-switch",
            "高亮（例：==key==）",
            "使用 ==文本== 语法标记重点内容，对齐 Typora 默认关闭规则，开启后即时生效。",
            md.enable_highlight,
            false,
            cx,
            |this, _, cx| {
                this.settings.markdown.enable_highlight = !this.settings.markdown.enable_highlight;
                this.persist_settings(cx);
                this.apply_markdown_settings(cx);
            },
        );

        let superscript_switch = self.switch_row(
            "md-superscript-switch",
            "上标（例：X^2^）",
            "使用 ^内容^ 语法渲染上标（含词内上标），开启后即时生效。",
            md.enable_superscript,
            false,
            cx,
            |this, _, cx| {
                this.settings.markdown.enable_superscript =
                    !this.settings.markdown.enable_superscript;
                this.persist_settings(cx);
                this.apply_markdown_settings(cx);
            },
        );

        let subscript_switch = self.switch_row(
            "md-subscript-switch",
            "下标（例：H~2~O）",
            "使用 ~内容~ 语法渲染下标（含词内下标，不影响 ~~删除线~~），开启后即时生效。",
            md.enable_subscript,
            false,
            cx,
            |this, _, cx| {
                this.settings.markdown.enable_subscript = !this.settings.markdown.enable_subscript;
                this.persist_settings(cx);
                this.apply_markdown_settings(cx);
            },
        );

        let syntax_card = self.section_card(vec![
            highlight_switch,
            div().h(px(1.)).mx(px(8.)).bg(theme.border).into_any_element(),
            superscript_switch,
            div().h(px(1.)).mx(px(8.)).bg(theme.border).into_any_element(),
            subscript_switch,
        ]);

        div()
            .max_w(px(648.))
            .mx_auto()
            .px(px(32.))
            .pt(px(40.))
            .pb(px(72.))
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Markdown 扩展语法"),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(theme.text_3)
                            .child("按 Typora 默认偏好管理扩展内联语法，默认关闭，开启后立即应用到当前文档。"),
                    ),
            )
            .child(syntax_card)
            .into_any_element()
    }

    fn filter_selector_row(
        &self,
        target: FilterTarget,
        title: &'static str,
        current_label: &'static str,
        is_custom: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let open = self.settings_ui.dropdown_open == Some(target);
        let trigger_id: &'static str = match target {
            FilterTarget::Tree => "filter-trigger-tree",
            FilterTarget::Library => "filter-trigger-library",
        };
        let cfg_id: &'static str = match target {
            FilterTarget::Tree => "filter-cfg-tree",
            FilterTarget::Library => "filter-cfg-library",
        };

        // 菜单经 deferred 层绘制，脱离滚动容器裁剪与兄弟节点绘制顺序。
        let dropdown = match target {
            FilterTarget::Tree => open
                .then(|| SettingsDropdownPin::new(self.render_tree_dropdown(cx))),
            FilterTarget::Library => open
                .then(|| SettingsDropdownPin::new(self.render_library_dropdown(cx))),
        };

        div()
            .relative()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(12.))
            .child(
                div()
                    .w(px(88.))
                    .flex_shrink_0()
                    .text_size(px(13.5))
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .id(trigger_id)
                            .h(px(FILTER_TRIGGER_H))
                            .px(px(10.))
                            .rounded(px(6.))
                            .bg(theme.window_bg)
                            .border_1()
                            .border_color(if open {
                                theme.accent
                            } else {
                                theme.border_strong
                            })
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(12.5))
                            .text_color(theme.text)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.settings_ui.dropdown_open = if open {
                                    None
                                } else {
                                    Some(target)
                                };
                                cx.notify();
                            }))
                            .child(div().flex_1().truncate().child(current_label))
                            .child(icons::icon(icons::CHEVRON_DOWN, 10., theme.text_3)),
                    )
                    .children(dropdown),
            )
            .when(is_custom, |el| {
                el.child(
                    div()
                        .id(cfg_id)
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(px(6.))
                        .bg(theme.window_bg)
                        .border_1()
                        .border_color(theme.border_strong)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(12.5))
                        .text_color(theme.text)
                        .hover(move |el| el.bg(theme.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_glob_modal(target, window, cx);
                        }))
                        .child("配置…"),
                )
            })
            .into_any_element()
    }

    fn render_tree_dropdown(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let current = self.settings.sidebar.tree_filter_mode;
        let options = [
            (TreeFilterMode::Supported, "支持的文件（Markdown 和纯文本）"),
            (TreeFilterMode::Custom, "自定义"),
            (TreeFilterMode::All, "所有文件"),
        ];
        let mut menu = div()
            .id("tree-filter-dropdown")
            .absolute()
            .top(px(4.))
            .left_0()
            .right_0()
            .p(px(4.))
            .rounded(px(7.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(-6.),
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col();

        for (idx, (mode, label)) in options.into_iter().enumerate() {
            let selected = current == mode;
            let key: SharedString = format!("tree-opt:{idx}").into();
            let hovered = self.is_hovered(&key);
            menu = menu.child(
                div()
                    .id(key.clone())
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(if selected { theme.text } else { theme.text_2 })
                    .when(selected, |el| el.bg(theme.selected))
                    .when(!selected && hovered, |el| el.bg(theme.hover))
                    .on_hover(cx.listener(hover_setter(key)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.sidebar.tree_filter_mode = mode;
                        this.settings_ui.dropdown_open = None;
                        this.persist_settings(cx);
                        this.refresh_sidebar(cx);
                        cx.notify();
                    }))
                    .child(div().w(px(14.)).flex().items_center().when(selected, |el| {
                        el.child(icons::icon(icons::CHECK, 11., theme.accent))
                    }))
                    .child(label),
            );
        }
        menu.into_any_element()
    }

    fn render_library_dropdown(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let current = self.settings.sidebar.library_filter_mode;
        let options = [
            (LibraryFilterMode::Supported, "支持的文件（Markdown 和纯文本）"),
            (LibraryFilterMode::Custom, "自定义"),
        ];
        let mut menu = div()
            .id("lib-filter-dropdown")
            .absolute()
            .top(px(4.))
            .left_0()
            .right_0()
            .p(px(4.))
            .rounded(px(7.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(-6.),
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col();

        for (idx, (mode, label)) in options.into_iter().enumerate() {
            let selected = current == mode;
            let key: SharedString = format!("lib-opt:{idx}").into();
            let hovered = self.is_hovered(&key);
            menu = menu.child(
                div()
                    .id(key.clone())
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(if selected { theme.text } else { theme.text_2 })
                    .when(selected, |el| el.bg(theme.selected))
                    .when(!selected && hovered, |el| el.bg(theme.hover))
                    .on_hover(cx.listener(hover_setter(key)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.sidebar.library_filter_mode = mode;
                        this.settings_ui.dropdown_open = None;
                        this.persist_settings(cx);
                        this.refresh_sidebar(cx);
                        cx.notify();
                    }))
                    .child(div().w(px(14.)).flex().items_center().when(selected, |el| {
                        el.child(icons::icon(icons::CHECK, 11., theme.accent))
                    }))
                    .child(label),
            );
        }
        menu.into_any_element()
    }

    pub(crate) fn render_glob_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.settings_ui.glob_modal.as_ref()?;
        let theme = self.theme;
        let title = match modal.target {
            FilterTarget::Tree => "文件树 — 自定义规则",
            FilterTarget::Library => "文件库 — 自定义规则",
        };

        let mut rows = div()
            .id("glob-rules-list")
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_h(px(240.))
            .overflow_y_scroll();
        for (idx, field) in modal.fields.iter().enumerate() {
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w(px(0.)).child(field.clone()))
                    .child(
                        div()
                            .id(("glob-del", idx))
                            .w(px(26.))
                            .h(px(26.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .text_color(theme.text_3)
                            .hover(move |el| el.bg(theme.hover).text_color(theme.danger))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_glob_rule_row(idx, cx);
                            }))
                            .child(icons::inherit(icons::TRASH, 13.)),
                    ),
            );
        }

        let card = div()
            .id("glob-modal-card")
            .w(px(460.))
            .p(px(20.))
            .rounded(px(10.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(16.)),
                blur_radius: px(40.),
                spread_radius: px(-10.),
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.close_glob_modal(cx);
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.save_glob_modal(window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(theme.text_2)
                    .child("添加 glob 匹配规则以选择显示哪些文件。以 \"!\" 开头的规则表示排除。例如：*.csv 或 !**/draft-*.md"),
            )
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(theme.panel_bg)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child("Markdown 和文本文件"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.text_3)
                            .child("默认已包含。若要排除某些格式，请使用 \"!\" 规则。"),
                    ),
            )
            .child(rows)
            .child(
                div().flex().child(
                    div()
                        .id("glob-add-rule")
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(theme.accent)
                        .hover(move |el| el.bg(theme.accent_soft))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_glob_rule_row(window, cx);
                        }))
                        .child("+ 添加规则"),
                ),
            )
            .when_some(modal.error.clone(), |el, err| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(err),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(
                        div()
                            .id("glob-cancel")
                            .px(px(14.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(theme.border_strong)
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(theme.text_2)
                            .hover(move |el| el.bg(theme.hover).text_color(theme.text))
                            .on_click(cx.listener(|this, _, _, cx| this.close_glob_modal(cx)))
                            .child("取消"),
                    )
                    .child(
                        div()
                            .id("glob-save")
                            .px(px(14.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .bg(theme.accent)
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_glob_modal(window, cx);
                            }))
                            .child("确定"),
                    ),
            );

        Some(
            div()
                .id("glob-modal-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x0000004d))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.close_glob_modal(cx)),
                )
                .child(card)
                .into_any_element(),
        )
    }

    fn image_settings_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mode = self.settings.images.mode;
        let allow_typora = self.settings.images.allow_typora;
        let mut radios = Vec::new();
        for (value, title, detail) in [
            (
                ImageMode::PerDocument,
                "每篇文档的资源目录",
                "复制到 ./${filename}.assets/，与文稿同名同目录",
            ),
            (
                ImageMode::SameDirectory,
                "与文档同目录",
                "图片直接放在 Markdown 文件旁边",
            ),
            (
                ImageMode::Custom,
                "自定义目录",
                "绝对路径，或相对于文档的路径",
            ),
            (
                ImageMode::Reference,
                "引用原图",
                "导入时不复制，直接写本地文件 URI",
            ),
        ] {
            radios.push(self.radio_row(value, title, detail, value == mode, cx));
        }
        let mut save_group = self.section_card(radios);
        if mode == ImageMode::Custom {
            save_group =
                save_group.child(div().px(px(12.)).pb(px(10.)).child(self.path_field.clone()));
        }
        let switch = self.switch_row(
            "typora-switch",
            "允许文档指定图片目录",
            "读取文档头部 YAML 中的 typora-copy-images-to 本地相对路径。",
            allow_typora,
            false,
            cx,
            |this, _, cx| {
                this.settings.images.allow_typora = !this.settings.images.allow_typora;
                this.persist_settings(cx);
                cx.notify();
            },
        );
        div()
            .max_w(px(648.))
            .mx_auto()
            .px(px(32.))
            .pt(px(40.))
            .pb(px(72.))
            .flex()
            .flex_col()
            .gap(px(30.))
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(21.))
                    .text_color(theme.text_3)
                    .child("插入图片时的落盘位置、命名规则与剪贴板处理，都集中在这一页。"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("保存位置"),
                    )
                    .child(save_group)
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(19.))
                            .text_color(theme.text_3)
                            .child("支持 ${filename} 变量；跨盘保存时自动改写为文件 URI。"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("文档覆盖"),
                    )
                    .child(self.section_card(vec![switch.into_any_element()])),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("剪贴板"),
                    )
                    .child(self.section_card(vec![
                        self.switch_row(
                            "paste-switch",
                            "粘贴时自动保存为 PNG",
                            "从剪贴板读取位图，按当前规则写入资源目录。此行为始终开启。",
                            true,
                            true,
                            cx,
                            |_, _, cx| cx.notify(),
                        )
                        .into_any_element(),
                    ])),
            )
            .into_any_element()
    }

    fn section_card(&self, children: Vec<AnyElement>) -> Div {
        let theme = self.theme;
        div()
            .flex()
            .flex_col()
            .p(px(4.))
            .bg(theme.panel_bg)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .children(children)
    }

    fn radio_row(
        &self,
        value: ImageMode,
        title: &'static str,
        detail: &'static str,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let key: SharedString = format!("radio:{}", value as u8).into();
        let hovered = self.is_hovered(&key);
        let element = div()
            .id(("image-mode", value as u8 as usize))
            .flex()
            .gap(px(11.))
            .p(px(12.))
            .mb(px(1.))
            .rounded(px(7.))
            .cursor_pointer()
            .on_hover(cx.listener(hover_setter(key.clone())))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings.images.mode = value;
                this.persist_settings(cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(15.))
                    .h(px(15.))
                    .mt(px(1.))
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(if selected {
                        theme.accent
                    } else {
                        theme.border_strong
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(selected, |el| {
                        el.child(div().w(px(7.)).h(px(7.)).rounded_full().bg(theme.accent))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .text_color(theme.text)
                            .when(selected, |el| el.font_weight(FontWeight(550.)))
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(theme.text_3)
                            .child(detail),
                    ),
            );
        hover_fade(
            element,
            key,
            hovered,
            theme,
            theme.text,
            theme.text,
            Some(theme.hover),
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn switch_row(
        &self,
        id: &'static str,
        title: &'static str,
        detail: &'static str,
        on: bool,
        disabled: bool,
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> AnyElement {
        let theme = self.theme;
        let key: SharedString = format!("switch:{id}").into();
        let hovered = !disabled && self.is_hovered(&key);
        // 从 Tween 读取进度；没有记录时直接落位到当前状态，切页与重开不回放。
        let progress = self.settings_ui.switch_progress(id, on);
        let knob_left = anim::lerp(2., 16., progress);
        let track_color = theme::mix(theme.border_strong, theme.accent, progress);

        // 每次都渲染同一类静态元素，避免静态/动画分支切换导致元素身份变化与抖动。
        let track = div()
            .relative()
            .w(px(34.))
            .h(px(20.))
            .flex_shrink_0()
            .rounded_full()
            .bg(track_color)
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(knob_left))
                    .w(px(16.))
                    .h(px(16.))
                    .rounded_full()
                    .bg(white()),
            );

        let element = div()
            .id(id)
            .flex()
            .items_start()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(7.))
            .when(disabled, |el| el.opacity(0.6))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_hover(cx.listener(hover_setter(key.clone())))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.settings_ui
                            .set_switch(id, on, Instant::now(), false);
                        callback(this, window, cx);
                    }))
            })
            .child(track)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(theme.text_3)
                            .child(detail),
                    ),
            );
        hover_fade(
            element,
            key,
            hovered,
            theme,
            theme.text,
            theme.text,
            Some(theme.hover),
        )
        .into_any_element()
    }
}

fn tree_filter_label(mode: TreeFilterMode) -> &'static str {
    match mode {
        TreeFilterMode::Supported => "支持的文件（Markdown 和纯文本）",
        TreeFilterMode::Custom => "自定义",
        TreeFilterMode::All => "所有文件",
    }
}

fn library_filter_label(mode: LibraryFilterMode) -> &'static str {
    match mode {
        LibraryFilterMode::Supported => "支持的文件（Markdown 和纯文本）",
        LibraryFilterMode::Custom => "自定义",
    }
}
