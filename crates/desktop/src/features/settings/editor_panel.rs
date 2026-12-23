//! 编辑器行为设置项渲染（7 组卡片，完整复刻 Typora 1.14.9「编辑器」分组，不含拼写检查）。

use std::time::Instant;

use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Styled, div, px,
};
use pumice_core::indent_preview_text;
use pumice_storage::{DefaultLineEnding, IndentSize};

use super::{SettingsEvent, SettingsView, catalog::SettingId, state::SettingsDropdown};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, DropdownOption, SegmentedControl, SegmentedOption,
    SelectRow, SwitchRow,
    theme::{ActiveTheme, fade, mix},
};

const INDENT_OPTIONS: &[(IndentSize, &str)] = &[
    (IndentSize::Auto, "自动 (Auto)"),
    (IndentSize::Spaces2, "2"),
    (IndentSize::Spaces3, "3"),
    (IndentSize::Spaces4, "4"),
    (IndentSize::Spaces5, "5"),
    (IndentSize::Tab, "Tab"),
];

fn indent_label(size: IndentSize) -> &'static str {
    INDENT_OPTIONS
        .iter()
        .find(|(s, _)| *s == size)
        .map_or("2", |(_, label)| *label)
}

/// 根据 `SettingId` 渲染「编辑器」分组下的单项设置行。
pub(super) fn render_editor_item(
    view: &SettingsView,
    id: SettingId,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let ed = view.editor;
    let entity = cx.entity();

    match id {
        SettingId::EditorIndentSize => render_indent_size(view, cx),

        SettingId::EditorPrettyIndent => {
            let toggle_entity = entity.clone();
            let switch = SwitchRow::new(
                "editor-pretty-indent-switch",
                "对齐缩进",
                "开启后按缩进宽度自动补齐引用、无序、有序与任务列表标记后的对齐空格（仅对空格缩进生效）",
                view.ui
                    .switch_progress("editor-pretty-indent-switch", ed.pretty_indent),
                move |_, _, cx| {
                    toggle_entity.update(cx, |this, cx| {
                        this.ui.set_switch(
                            "editor-pretty-indent-switch",
                            ed.pretty_indent,
                            Instant::now(),
                            false,
                        );
                        this.editor.pretty_indent = !this.editor.pretty_indent;
                        cx.emit(SettingsEvent::EditorChanged(this.editor));
                        cx.notify();
                    });
                },
            );
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(switch)
                .child(render_indent_preview(ed.indent_size, ed.pretty_indent, cx))
                .into_any_element()
        }

        SettingId::EditorAutoPairBrackets => SwitchRow::new(
            "editor-auto-pair-brackets-switch",
            "匹配括号和引号",
            "输入括号与引号时按语境自动补齐右侧符号、支持跳过右符号与退格成对消除",
            view.ui
                .switch_progress("editor-auto-pair-brackets-switch", ed.auto_pair_brackets),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-auto-pair-brackets-switch",
                        ed.auto_pair_brackets,
                        Instant::now(),
                        false,
                    );
                    this.editor.auto_pair_brackets = !this.editor.auto_pair_brackets;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorAutoPairMarkdown => {
            let enabled = ed.auto_pair_brackets;
            let progress = if enabled {
                view.ui
                    .switch_progress("editor-auto-pair-markdown-switch", ed.auto_pair_markdown)
            } else {
                0.0
            };
            SwitchRow::new(
                "editor-auto-pair-markdown-switch",
                "匹配 Markdown 字符",
                "输入 * / _ / ` / $ 时自动补齐闭合符号并支持退格成对消除（关闭「匹配括号和引号」时自动失效）",
                progress,
                move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        if !this.editor.auto_pair_brackets {
                            return;
                        }
                        this.ui.set_switch(
                            "editor-auto-pair-markdown-switch",
                            ed.auto_pair_markdown,
                            Instant::now(),
                            false,
                        );
                        this.editor.auto_pair_markdown = !this.editor.auto_pair_markdown;
                        cx.emit(SettingsEvent::EditorChanged(this.editor));
                        cx.notify();
                    });
                },
            )
            .disabled(!enabled)
            .into_any_element()
        }

        SettingId::EditorEmojiAutocomplete => SwitchRow::new(
            "editor-emoji-autocomplete-switch",
            "开启 Emoji 自动补全",
            "实时模式下输入 :shortcode 时弹出浮动候选框，关闭后立即隐藏已有浮层",
            view.ui
                .switch_progress("editor-emoji-autocomplete-switch", ed.enable_emoji_autocomplete),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-emoji-autocomplete-switch",
                        ed.enable_emoji_autocomplete,
                        Instant::now(),
                        false,
                    );
                    this.editor.enable_emoji_autocomplete = !this.editor.enable_emoji_autocomplete;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorExpandSimpleBlock => SwitchRow::new(
            "editor-expand-simple-block-switch",
            "显示当前块元素的 Markdown 源码（支持标题等块元素）",
            "关闭后聚焦标题时隐藏 # 前缀，聚焦链接定义与脚注定义保持渲染态（行首退格降级与快捷键仍有效）",
            view.ui
                .switch_progress("editor-expand-simple-block-switch", ed.expand_simple_block),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-expand-simple-block-switch",
                        ed.expand_simple_block,
                        Instant::now(),
                        false,
                    );
                    this.editor.expand_simple_block = !this.editor.expand_simple_block;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorCopyMarkdown => SwitchRow::new(
            "editor-copy-markdown-switch",
            "当复制纯文本时复制 Markdown 源码",
            "关闭后实时模式 Ctrl+C / Ctrl+X 写入渲染后纯文本；源码模式与代码块/公式/HTML/YAML 内始终原样复制",
            view.ui
                .switch_progress("editor-copy-markdown-switch", ed.copy_markdown_by_default),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-copy-markdown-switch",
                        ed.copy_markdown_by_default,
                        Instant::now(),
                        false,
                    );
                    this.editor.copy_markdown_by_default = !this.editor.copy_markdown_by_default;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorLineWiseCopyCut => SwitchRow::new(
            "editor-line-wise-copy-cut-switch",
            "无选区时复制或剪切整行",
            "在实时与源码模式下，无选区按 Ctrl+C 复制当前整行，按 Ctrl+X 移除整行及换行符",
            view.ui
                .switch_progress("editor-line-wise-copy-cut-switch", ed.line_wise_copy_cut),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-line-wise-copy-cut-switch",
                        ed.line_wise_copy_cut,
                        Instant::now(),
                        false,
                    );
                    this.editor.line_wise_copy_cut = !this.editor.line_wise_copy_cut;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorDefaultLineEnding => render_default_line_ending(ed.default_line_ending, cx),

        SettingId::EditorTypewriterMode => SwitchRow::new(
            "editor-typewriter-mode-switch",
            "启用打字机模式",
            "首尾增加半屏留白使首末行均可居中显示（快捷键 F9）",
            view.ui
                .switch_progress("editor-typewriter-mode-switch", ed.typewriter_mode),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-typewriter-mode-switch",
                        ed.typewriter_mode,
                        Instant::now(),
                        false,
                    );
                    this.editor.typewriter_mode = !this.editor.typewriter_mode;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorFocusMode => SwitchRow::new(
            "editor-focus-mode-switch",
            "启用专注模式",
            "淡化非当前块或段落，聚焦正在编辑的内容（快捷键 F8）",
            view.ui
                .switch_progress("editor-focus-mode-switch", ed.focus_mode),
            move |_, _, cx| {
                entity.update(cx, |this, cx| {
                    this.ui.set_switch(
                        "editor-focus-mode-switch",
                        ed.focus_mode,
                        Instant::now(),
                        false,
                    );
                    this.editor.focus_mode = !this.editor.focus_mode;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                });
            },
        )
        .into_any_element(),

        SettingId::EditorTypewriterMiddle => {
            let enabled = ed.typewriter_mode;
            let progress = if enabled {
                view.ui.switch_progress(
                    "editor-typewriter-middle-switch",
                    ed.always_keep_caret_in_middle,
                )
            } else {
                0.0
            };
            SwitchRow::new(
                "editor-typewriter-middle-switch",
                "在打字机模式下，始终保证光标在屏幕中间",
                "移动光标或编辑时自动将当前行平稳滚动至视口中央",
                progress,
                move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        if !this.editor.typewriter_mode {
                            return;
                        }
                        this.ui.set_switch(
                            "editor-typewriter-middle-switch",
                            ed.always_keep_caret_in_middle,
                            Instant::now(),
                            false,
                        );
                        this.editor.always_keep_caret_in_middle =
                            !this.editor.always_keep_caret_in_middle;
                        cx.emit(SettingsEvent::EditorChanged(this.editor));
                        cx.notify();
                    });
                },
            )
            .disabled(!enabled)
            .into_any_element()
        }

        SettingId::EditorTurnOffTypewriterFocus => render_turn_off_typewriter_focus(
            ed.typewriter_mode || ed.focus_mode,
            cx,
        ),

        _ => div().into_any_element(),
    }
}

fn render_indent_size(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let current = view.editor.indent_size;
    let entity = cx.entity();

    let options = INDENT_OPTIONS.iter().map(|&(choice, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, current == choice, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.editor.indent_size = choice;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::EditorChanged(this.editor));
                cx.notify();
            });
        })
    });

    let toggle_entity = entity.clone();
    SelectRow::new(
        "默认缩进",
        "editor-indent-size-trigger",
        "editor-indent-size-dropdown",
        indent_label(current),
        view.ui.dropdown_open == Some(SettingsDropdown::IndentSize),
        move |_, _, cx| {
            toggle_entity.update(cx, |this, cx| {
                this.commit_pending_inputs_silent(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::IndentSize))
                .then_some(SettingsDropdown::IndentSize);
                cx.notify();
            });
        },
    )
    .detail("作用于工具栏、命令或快捷键创建的引用与列表，以及列表 Tab 缩进与回车续写")
    .options(options)
    .into_any_element()
}

fn render_indent_preview(
    size: IndentSize,
    pretty: bool,
    cx: &Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let sample = indent_preview_text(size.into(), pretty);
    let preview_bg = mix(
        theme.surfaces.window_bg,
        theme.text.primary,
        if theme.dark { 0.05 } else { 0.03 },
    );

    let mut lines = div().flex().flex_col().gap(px(1.));
    for raw_line in sample.split('\n') {
        // 将 `\t` 展开为 4 个不换行空格以稳定呈现制表符缩进层级，空格统一转为不换行空格避免折叠。
        let expanded = raw_line.replace('\t', "    ").replace(' ', "\u{00a0}");
        lines = lines.child(
            div()
                .font_family(theme.mono())
                .text_size(px(12.5))
                .line_height(px(19.))
                .text_color(theme.text.secondary)
                .child(expanded),
        );
    }

    div()
        .w_full()
        .px(px(16.))
        .pb(px(14.))
        .child(
            div()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .rounded(px(6.))
                .bg(preview_bg)
                .border_1()
                .border_color(fade(theme.borders.subtle, 0.9))
                .child(lines),
        )
        .into_any_element()
}

fn render_default_line_ending(
    current: DefaultLineEnding,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let active_idx = match current {
        DefaultLineEnding::Lf => 0,
        DefaultLineEnding::Crlf => 1,
    };

    let mut seg = SegmentedControl::new("editor-default-line-ending", active_idx, 288.);
    for (id, label, target) in [
        ("editor-eol-lf", "LF (Unix Style)", DefaultLineEnding::Lf),
        (
            "editor-eol-crlf",
            "CRLF (Windows Style)",
            DefaultLineEnding::Crlf,
        ),
    ] {
        let opt_entity = entity.clone();
        seg = seg.option(SegmentedOption::new(id, label, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                if this.editor.default_line_ending != target {
                    this.editor.default_line_ending = target;
                    cx.emit(SettingsEvent::EditorChanged(this.editor));
                    cx.notify();
                }
            });
        }));
    }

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
                        .child("新文件的默认换行符"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("仅作用于新建空白文档及尚无换行符的单行文档；打开已有文件保持原换行符"),
                ),
        )
        .child(div().w(px(288.)).flex_shrink_0().child(seg))
        .into_any_element()
}

fn render_turn_off_typewriter_focus(
    any_active: bool,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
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
                        .child("快速复位"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("同时关闭打字机模式与专注模式，并跨窗口同步状态"),
                ),
        )
        .child(
            Button::new("editor-turn-off-tf", "关闭 打字机模式 / 专注模式")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .disabled(!any_active)
                .on_click(move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        if this.editor.typewriter_mode || this.editor.focus_mode {
                            cx.emit(SettingsEvent::DisableTypewriterAndFocusMode);
                        }
                    });
                }),
        )
        .into_any_element()
}
