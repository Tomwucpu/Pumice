//! Markdown 设置分组渲染（6 张 Winc 卡片、28 项设置，单行构建器供分类视图与跨分组搜索视图共用）。

use std::time::Instant;

use gpui::{
    AnyElement, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};
use pumice_storage::{
    DEFAULT_CODE_LANG_LAST_USED, DefaultCodeLangTrigger, HeadingStyle, MathAutoNumbering,
    MathCopyFormat, MermaidTheme, OrderedListStyle, UnorderedListStyle,
};

use super::{SettingsEvent, SettingsView, catalog::SettingId, state::SettingsDropdown};
use crate::ui::{
    DeferredPopoverPin, DropdownOption, MenuItem, MenuSurface, PopoverAlign, PopoverPlacement,
    SegmentedControl, SegmentedOption, SelectRow, SwitchRow, bind_submit_cancel, icons,
    theme::{ActiveTheme, mix},
};

const HEADING_STYLE_OPTIONS: &[(HeadingStyle, &str)] = &[
    (HeadingStyle::Atx, "ATX 样式（# 标题）"),
    (HeadingStyle::AtxWithSuffix, "带后缀的 ATX 样式（# 标题 #）"),
    (HeadingStyle::Setext, "Setext 样式（=== / ---）"),
    (
        HeadingStyle::VariableWidthSetext,
        "变宽 Setext 样式（按标题等宽）",
    ),
];

const UL_STYLE_OPTIONS: &[(UnorderedListStyle, &str)] = &[
    (UnorderedListStyle::Dash, "-（短横线）"),
    (UnorderedListStyle::Plus, "+（加号）"),
    (UnorderedListStyle::Asterisk, "*（星号）"),
];

const OL_STYLE_OPTIONS: &[(OrderedListStyle, &str)] = &[
    (OrderedListStyle::Increment, "递增编号（1. 2. 3.）"),
    (OrderedListStyle::FixedOne, "固定使用 1.（1. 1. 1.）"),
];

const CODE_INDENT_OPTIONS: &[(u8, &str)] = &[
    (2, "2 个空格"),
    (3, "3 个空格"),
    (4, "4 个空格"),
    (5, "5 个空格"),
];

const CODE_LANG_TRIGGER_OPTIONS: &[(DefaultCodeLangTrigger, &str)] = &[
    (DefaultCodeLangTrigger::Markdown, "输入 ``` 围栏时"),
    (DefaultCodeLangTrigger::Menubar, "通过菜单或快捷键插入时"),
    (DefaultCodeLangTrigger::Both, "两者皆是"),
];

const MATH_NUMBERING_OPTIONS: &[(MathAutoNumbering, &str)] = &[
    (MathAutoNumbering::None, "不启用公式的自动编号"),
    (MathAutoNumbering::Ams, "根据 AMS 规则自动编号"),
    (MathAutoNumbering::All, "对所有公式使用自动编号"),
];

const MATH_COPY_FORMAT_OPTIONS: &[(MathCopyFormat, &str)] = &[
    (MathCopyFormat::Svg, "使用 SVG"),
    (MathCopyFormat::Latex, "使用 LaTeX 代码"),
];

const WHITESPACE_MODE_OPTIONS: &[(bool, &str)] = &[
    (false, "保留连续空格和单个换行"),
    (true, "忽略连续空格和单个换行"),
];

/// 与编辑器围栏联想保持一致的常用代码块语言候选表。
const CODE_LANG_SUGGESTIONS: &[&str] = &[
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

fn render_mermaid_theme(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let active_idx = match view.markdown.mermaid_theme {
        MermaidTheme::Classic => 0,
        MermaidTheme::Studio => 1,
    };

    let classic_entity = entity.clone();
    let studio_entity = entity;
    let control = div().w(px(176.)).flex_shrink_0().child(
        SegmentedControl::new("md-mermaid-theme-segmented", active_idx, 176.)
            .option(SegmentedOption::new(
                "md-mermaid-theme-classic",
                "经典",
                move |_, _, cx| {
                    classic_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if this.markdown.mermaid_theme != MermaidTheme::Classic {
                            this.markdown.mermaid_theme = MermaidTheme::Classic;
                            cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                            cx.notify();
                        }
                    });
                },
            ))
            .option(SegmentedOption::new(
                "md-mermaid-theme-studio",
                "Studio",
                move |_, _, cx| {
                    studio_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if this.markdown.mermaid_theme != MermaidTheme::Studio {
                            this.markdown.mermaid_theme = MermaidTheme::Studio;
                            cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                            cx.notify();
                        }
                    });
                },
            )),
    );

    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("图表主题"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("切换 Mermaid 图表默认配色风格（经典为 Mermaid 原版配色，Studio 为现代低噪风格；文档源码 init 配置仍优先）"),
                ),
        )
        .child(control)
        .into_any_element()
}

fn toggle_switch_row(
    view: &SettingsView,
    id: &'static str,
    title: &'static str,
    detail: &'static str,
    checked: bool,
    cx: &mut Context<SettingsView>,
    mutate: impl Fn(&mut pumice_storage::MarkdownSettings) + 'static,
) -> AnyElement {
    let entity = cx.entity();
    SwitchRow::new(
        id,
        title,
        detail,
        view.ui.switch_progress(id, checked),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(id, checked, Instant::now(), false);
                mutate(&mut this.markdown);
                cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

/// 根据 `SettingId` 渲染「Markdown」分组下的单项设置行。
pub(super) fn render_markdown_item(
    view: &SettingsView,
    id: SettingId,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let md = &view.markdown;

    match id {
        // ── 1. Markdown 语法偏好 ──
        SettingId::MdStrictMode => toggle_switch_row(
            view,
            "md-strict-mode-switch",
            "严格模式",
            "严格遵循 CommonMark/GFM 侧翼规则，插入或转换块级元素时自动补齐空行分隔",
            md.strict_mode,
            cx,
            |m| m.strict_mode = !m.strict_mode,
        ),
        SettingId::MdHeadingStyle => render_select_setting(
            view,
            "标题样式",
            "选择快捷键与工具栏生成标题时的 Markdown 语法风格（ATX / ATX 后缀 / Setext）",
            "md-heading-style-trigger",
            "md-heading-style-dropdown",
            SettingsDropdown::MdHeadingStyle,
            HEADING_STYLE_OPTIONS,
            md.heading_style,
            cx,
            |m, val| m.heading_style = val,
        ),
        SettingId::MdUlStyle => render_select_setting(
            view,
            "无序列表",
            "设置工具栏与快捷键创建无序列表和任务列表时使用的默认项目符号（- / + / *）",
            "md-ul-style-trigger",
            "md-ul-style-dropdown",
            SettingsDropdown::MdUlStyle,
            UL_STYLE_OPTIONS,
            md.ul_style,
            cx,
            |m, val| m.ul_style = val,
        ),
        SettingId::MdOlStyle => render_select_setting(
            view,
            "有序列表",
            "选择创建及回车续写有序列表时采用递增编号（1. 2. 3.）或统一固定 1.",
            "md-ol-style-trigger",
            "md-ol-style-dropdown",
            SettingsDropdown::MdOlStyle,
            OL_STYLE_OPTIONS,
            md.ol_style,
            cx,
            |m, val| m.ol_style = val,
        ),

        // ── 2. Markdown 扩展语法 ──
        SettingId::MdAutoLink => toggle_switch_row(
            view,
            "md-auto-link-switch",
            "自动识别链接",
            "自动将正文中的 http(s):// 网址与 mailto:user@example.com 邮箱识别为可点击链接",
            md.enable_auto_link,
            cx,
            |m| m.enable_auto_link = !m.enable_auto_link,
        ),
        SettingId::MdInlineMath => toggle_switch_row(
            view,
            "md-inline-math-switch",
            "内联公式（例：$x$）",
            "使用 $...$ 语法渲染行内 LaTeX 公式，关闭后避免货币符号被误解析为公式",
            md.enable_inline_math,
            cx,
            |m| m.enable_inline_math = !m.enable_inline_math,
        ),
        SettingId::MdSubscript => toggle_switch_row(
            view,
            "md-subscript-switch",
            "下标（例：H~2~O）",
            "使用 ~内容~ 语法渲染下标（含词内下标，不影响 ~~删除线~~），开启后即时生效",
            md.enable_subscript,
            cx,
            |m| m.enable_subscript = !m.enable_subscript,
        ),
        SettingId::MdSuperscript => toggle_switch_row(
            view,
            "md-superscript-switch",
            "上标（例：X^2^）",
            "使用 ^内容^ 语法渲染上标（含词内上标），开启后即时生效",
            md.enable_superscript,
            cx,
            |m| m.enable_superscript = !m.enable_superscript,
        ),
        SettingId::MdHighlight => toggle_switch_row(
            view,
            "md-highlight-switch",
            "高亮（例：==key==）",
            "使用 ==文本== 语法标记重点内容，开启后即时生效",
            md.enable_highlight,
            cx,
            |m| m.enable_highlight = !m.enable_highlight,
        ),
        SettingId::MdAlert => toggle_switch_row(
            view,
            "md-alert-switch",
            "GitHub 风格警报框",
            "将 > [!NOTE] / [!TIP] / [!WARNING] 等引用块渲染为彩色警报卡片，关闭后按普通引用显示",
            md.enable_alert,
            cx,
            |m| m.enable_alert = !m.enable_alert,
        ),
        SettingId::MdDiagram => toggle_switch_row(
            view,
            "md-diagram-switch",
            "图表",
            "将 ```mermaid 围栏代码块渲染为可视化图表卡片，关闭后按普通代码块显示",
            md.enable_diagram,
            cx,
            |m| m.enable_diagram = !m.enable_diagram,
        ),
        SettingId::MdMermaidTheme => render_mermaid_theme(view, cx),

        // ── 3. 代码块 ──
        SettingId::MdCodeLineNumbers => toggle_switch_row(
            view,
            "md-code-line-numbers-switch",
            "显示行号",
            "在实时模式的代码块左侧显示行号槽，开启或关闭后即时生效",
            md.show_code_line_numbers,
            cx,
            |m| m.show_code_line_numbers = !m.show_code_line_numbers,
        ),
        SettingId::MdCodeLineWrapping => toggle_switch_row(
            view,
            "md-code-line-wrapping-switch",
            "代码块自动换行",
            "关闭后超长代码行不折行，支持横向滚轮滑动与光标自动跟随",
            md.code_line_wrapping,
            cx,
            |m| m.code_line_wrapping = !m.code_line_wrapping,
        ),
        SettingId::MdCodeShiftTabAutoIndent => toggle_switch_row(
            view,
            "md-code-shift-tab-indent-switch",
            "按 Shift+Tab 时自动调整所选代码缩进",
            "在代码块内按 Shift+Tab 时根据括号与冒号嵌套层级自动重排当前行或选区缩进",
            md.shift_tab_auto_indent,
            cx,
            |m| m.shift_tab_auto_indent = !m.shift_tab_auto_indent,
        ),
        SettingId::MdCodeIndentSize => render_select_setting(
            view,
            "代码缩进",
            "代码块内按 Tab / Shift+Tab 缩进与自动调整缩进时使用的空格宽度（2–5）",
            "md-code-indent-size-trigger",
            "md-code-indent-size-dropdown",
            SettingsDropdown::MdCodeIndentSize,
            CODE_INDENT_OPTIONS,
            md.effective_code_indent_size(),
            cx,
            |m, val| m.code_indent_size = val,
        ),
        SettingId::MdDefaultCodeLang => render_default_code_lang(view, cx),
        SettingId::MdDefaultCodeLangTrigger => render_select_setting(
            view,
            "自动添加默认代码块语言的时机",
            "决定输入 ``` 回车锁定、菜单/快捷键插入代码块或两者皆是时填入默认语言",
            "md-default-code-lang-trigger-btn",
            "md-default-code-lang-trigger-dropdown",
            SettingsDropdown::MdDefaultCodeLangTrigger,
            CODE_LANG_TRIGGER_OPTIONS,
            md.default_code_lang_option,
            cx,
            |m, val| m.default_code_lang_option = val,
        ),

        // ── 4. 公式 ──
        SettingId::MdLatexDelimiters => toggle_switch_row(
            view,
            "md-latex-delimiters-switch",
            "LaTeX 风格定界符（\\( \\) 与 \\[ \\]）",
            "支持使用 \\(...\\) 书写行内公式、\\[...\\] 书写块级公式（独立于 $...$ 开关）",
            md.enable_latex_delimiters,
            cx,
            |m| m.enable_latex_delimiters = !m.enable_latex_delimiters,
        ),
        SettingId::MdCodeBlockMath => toggle_switch_row(
            view,
            "md-code-block-math-switch",
            "代码块公式（```math）",
            "将语言为 math 的围栏代码块解析并渲染为块级公式，关闭后按普通代码块处理",
            md.enable_code_block_math,
            cx,
            |m| m.enable_code_block_math = !m.enable_code_block_math,
        ),
        SettingId::MdPhysicsPackage => toggle_switch_row(
            view,
            "md-physics-package-switch",
            "启用 physics 宏包（可能覆盖标准命令）",
            "启用 MathJax physics 扩展（如 \\dv、\\bra、\\ket），可能覆盖标准 \\div、\\Re 等命令",
            md.allow_physics_conflict,
            cx,
            |m| m.allow_physics_conflict = !m.allow_physics_conflict,
        ),
        SettingId::MdLegacyInlineMath => toggle_switch_row(
            view,
            "md-legacy-inline-math-switch",
            "旧版行内公式解析（兼容模式）",
            "放宽单行 $...$ 匹配规则，允许开闭空格与闭 $ 后紧跟数字（如 $ x $、$a$1）",
            md.legacy_inline_math_parse,
            cx,
            |m| m.legacy_inline_math_parse = !m.legacy_inline_math_parse,
        ),
        SettingId::MdMathAutoNumbering => render_select_setting(
            view,
            "公式自动编号",
            "控制块级公式自动编号方式（手动 \\tag{...} 在任意模式下均可用）",
            "md-math-auto-numbering-trigger",
            "md-math-auto-numbering-dropdown",
            SettingsDropdown::MdMathAutoNumbering,
            MATH_NUMBERING_OPTIONS,
            md.auto_numbering_for_math,
            cx,
            |m, val| m.auto_numbering_for_math = val,
        ),
        SettingId::MdMathCopyFormat => render_select_setting(
            view,
            "当复制为无格式 HTML 时公式格式",
            "选择「复制为 HTML 代码」时将公式输出为内联 MathJax SVG 矢量图或原始 LaTeX 代码",
            "md-math-copy-format-trigger",
            "md-math-copy-format-dropdown",
            SettingsDropdown::MdMathCopyFormat,
            MATH_COPY_FORMAT_OPTIONS,
            md.math_format_on_copy,
            cx,
            |m, val| m.math_format_on_copy = val,
        ),

        // ── 5. 空格与换行 ──
        SettingId::MdIndentFirstLine => toggle_switch_row(
            view,
            "md-indent-first-line-switch",
            "首行缩进",
            "在实时模式下为普通正文段落首行自动增加 2em 缩进（不影响标题、列表与代码块）",
            md.indent_first_line,
            cx,
            |m| m.indent_first_line = !m.indent_first_line,
        ),
        SettingId::MdShowBrTags => toggle_switch_row(
            view,
            "md-show-br-tags-switch",
            "编辑时显示 <br/>",
            "在实时模式下将行内 <br/> 硬换行位置显示为淡色只读标记，便于识别显式换行",
            md.show_br_tags,
            cx,
            |m| m.show_br_tags = !m.show_br_tags,
        ),
        SettingId::MdIgnoreLineBreak => render_select_setting(
            view,
            "编辑时空格与换行",
            "选择在实时模式下保留原样，或忽略连续空格并将普通正文段落中的单个换行合并排版",
            "md-whitespace-mode-trigger",
            "md-whitespace-mode-dropdown",
            SettingsDropdown::MdWhitespaceMode,
            WHITESPACE_MODE_OPTIONS,
            md.ignore_line_break,
            cx,
            |m, val| m.ignore_line_break = val,
        ),

        // ── 6. 输入与标点兼容 ──
        SettingId::MdRemapCjkPunctuation => toggle_switch_row(
            view,
            "md-remap-cjk-punctuation-switch",
            "中文标点兼容",
            "中文输入法下支持 ··· 建代码块、》 空格引用、- 【】 任务框、【TOC】 目录与 ——— 分割线",
            md.remap_cjk_punctuation,
            cx,
            |m| m.remap_cjk_punctuation = !m.remap_cjk_punctuation,
        ),

        _ => div().into_any_element(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_select_setting<T: Copy + PartialEq + 'static>(
    view: &SettingsView,
    title: &'static str,
    detail: &'static str,
    trigger_id: &'static str,
    menu_id: &'static str,
    dropdown: SettingsDropdown,
    choices: &[(T, &'static str)],
    current: T,
    cx: &mut Context<SettingsView>,
    apply: impl Fn(&mut pumice_storage::MarkdownSettings, T) + Copy + 'static,
) -> AnyElement {
    let entity = cx.entity();
    let current_label = choices
        .iter()
        .find(|(v, _)| *v == current)
        .map_or(choices[0].1, |(_, label)| *label);

    let options = choices.iter().map(|&(choice, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, current == choice, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                apply(&mut this.markdown, choice);
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                cx.notify();
            });
        })
    });

    let toggle_entity = entity.clone();
    SelectRow::new(
        title,
        trigger_id,
        menu_id,
        current_label,
        view.ui.dropdown_open == Some(dropdown),
        move |_, _, cx| {
            toggle_entity.update(cx, |this, cx| {
                this.commit_pending_inputs_silent(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open != Some(dropdown)).then_some(dropdown);
                cx.notify();
            });
        },
    )
    .detail(detail)
    .options(options)
    .into_any_element()
}

fn filter_code_languages(query: &str) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    let mut list: Vec<&'static str> = if q.is_empty() {
        CODE_LANG_SUGGESTIONS.to_vec()
    } else {
        CODE_LANG_SUGGESTIONS
            .iter()
            .copied()
            .filter(|lang| lang.contains(&q))
            .collect()
    };
    list.sort_by(|a, b| {
        let a_prefix = !q.is_empty() && a.starts_with(&q);
        let b_prefix = !q.is_empty() && b.starts_with(&q);
        b_prefix.cmp(&a_prefix).then_with(|| a.cmp(b))
    });
    list
}

fn render_default_code_lang(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let open = view.ui.dropdown_open == Some(SettingsDropdown::MdDefaultCodeLang);
    let current = view.markdown.default_code_lang.clone();
    let query = if view.ui.code_lang_dirty {
        view.default_code_lang_field.read(cx).text()
    } else {
        String::new()
    };
    let filtered = filter_code_languages(&query);

    let submit_entity = entity.clone();
    let cancel_entity = entity.clone();
    let input = bind_submit_cancel(
        div()
            .w(px(156.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(view.default_code_lang_field.clone()),
        move |_, cx| {
            submit_entity.update(cx, |this, cx| {
                this.commit_default_code_lang(cx);
                this.ui.dropdown_open = None;
                cx.notify();
            });
        },
        move |_, cx| {
            cancel_entity.update(cx, |this, cx| {
                this.sync_default_code_lang_field(cx);
                this.ui.dropdown_open = None;
                cx.notify();
            });
        },
    );

    let toggle_entity = entity.clone();
    let trigger_bg = if theme.dark {
        mix(theme.surfaces.panel_bg, theme.text.primary, 0.12)
    } else {
        mix(theme.surfaces.window_bg, theme.text.primary, 0.105)
    };
    let trigger_hover_bg = if theme.dark {
        mix(theme.surfaces.panel_bg, theme.text.primary, 0.18)
    } else {
        mix(theme.surfaces.window_bg, theme.text.primary, 0.155)
    };
    let trigger_btn = div()
        .id("md-default-code-lang-toggle")
        .w(px(28.))
        .h(px(28.))
        .rounded(px(6.))
        .bg(if open { trigger_hover_bg } else { trigger_bg })
        .hover(move |s| s.bg(trigger_hover_bg))
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            toggle_entity.update(cx, |this, cx| {
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::MdDefaultCodeLang))
                .then_some(SettingsDropdown::MdDefaultCodeLang);
                cx.notify();
            });
        })
        .child(icons::icon(icons::CHEVRON_DOWN, 11., theme.text.muted));

    let dropdown = open.then(|| {
        let empty_selected = current.is_empty();
        let last_selected = current == DEFAULT_CODE_LANG_LAST_USED;
        let empty_entity = entity.clone();
        let last_entity = entity.clone();

        let mut list = div()
            .id("md-default-code-lang-list")
            .max_h(px(220.))
            .overflow_y_scroll()
            .flex()
            .flex_col();

        for (idx, lang) in filtered.into_iter().enumerate() {
            let selected = current.eq_ignore_ascii_case(lang);
            let opt_entity = entity.clone();
            list = list.child(
                MenuItem::new(("md-default-code-lang-opt", idx), lang)
                    .checkmark(selected)
                    .selected(selected)
                    .on_click(move |_, _, cx| {
                        opt_entity.update(cx, |this, cx| {
                            this.markdown.default_code_lang = lang.to_owned();
                            this.sync_default_code_lang_field(cx);
                            this.ui.dropdown_open = None;
                            cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                            cx.notify();
                        });
                    }),
            );
        }

        let menu = MenuSurface::new("md-default-code-lang-menu")
            .width(196.)
            .padding(4.)
            .radius(8.)
            .child(
                MenuItem::new("md-default-code-lang-empty", "(空)")
                    .checkmark(empty_selected)
                    .selected(empty_selected)
                    .on_click(move |_, _, cx| {
                        empty_entity.update(cx, |this, cx| {
                            this.markdown.default_code_lang.clear();
                            this.sync_default_code_lang_field(cx);
                            this.ui.dropdown_open = None;
                            cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                            cx.notify();
                        });
                    }),
            )
            .child(
                MenuItem::new("md-default-code-lang-last", "上次使用的")
                    .checkmark(last_selected)
                    .selected(last_selected)
                    .on_click(move |_, _, cx| {
                        last_entity.update(cx, |this, cx| {
                            this.markdown.default_code_lang =
                                DEFAULT_CODE_LANG_LAST_USED.to_owned();
                            this.sync_default_code_lang_field(cx);
                            this.ui.dropdown_open = None;
                            cx.emit(SettingsEvent::MarkdownChanged(this.markdown.clone()));
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .h(px(1.))
                    .my(px(3.))
                    .mx(px(4.))
                    .bg(theme.borders.subtle),
            )
            .child(list);

        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::AutoFlip)
            .align(PopoverAlign::End)
            .fill_anchor()
            .gap(4.)
            .bottom_margin(10.)
    });

    div()
        .relative()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("默认的代码块语言"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child(
                            "新建代码块时自动填入的语言标识（留空、沿用上次使用的语言，或指定任意语言）",
                        ),
                ),
        )
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_shrink_0()
                .child(input)
                .child(trigger_btn)
                .children(dropdown),
        )
        .into_any_element()
}
