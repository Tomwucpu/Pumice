//! 居中命令面板（支持模糊过滤、键盘上下选择与点击执行）。

use gpui::{prelude::*, *};
use pumice_storage::ShortcutCommandId;

use super::Workspace;
use crate::ui::{
    AppShortcuts, Backdrop, EmptyState, Field, ListRow, SmoothScrollHandle, anim, icons,
    smooth_scroll_box,
    theme::{ActiveTheme, fade, metrics},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Format(pumice_core::FormatCmd),
    CopyMarkdown,
    CopyHtml,
    CopyPlain,
    PastePlain,
    New,
    NewWindow,
    Open,
    OpenFolder,
    QuickOpen,
    Save,
    SaveAs,
    Rename,
    ReloadFromDisk,
    RevealFile,
    Find,
    Replace,
    SearchFiles,
    Source,
    TogglePreviewMode,
    Sidebar,
    ShowOutline,
    ShowFileList,
    ShowFileTree,
    ToggleStatusBar,
    ToggleToolbar,
    ToggleFocusMode,
    ToggleTypewriterMode,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleView,
    Theme,
    Settings,
    CloseWindow,
    Picture,
    CodeBlock,
    MathBlock,
    FrontMatter,
    TableSource,
}

const COMMANDS: &[(Command, &str, Option<ShortcutCommandId>)] = &[
    (Command::New, "新建文档", Some(ShortcutCommandId::FileNew)),
    (Command::NewWindow, "新建窗口", Some(ShortcutCommandId::FileNewWindow)),
    (Command::Open, "打开文件…", Some(ShortcutCommandId::FileOpen)),
    (Command::OpenFolder, "打开文件夹…", Some(ShortcutCommandId::FileOpenFolder)),
    (Command::QuickOpen, "快速打开…", Some(ShortcutCommandId::FileQuickOpen)),
    (Command::Save, "保存", Some(ShortcutCommandId::FileSave)),
    (Command::SaveAs, "另存为…", Some(ShortcutCommandId::FileSaveAs)),
    (Command::Rename, "重命名当前文件…", None),
    (Command::ReloadFromDisk, "从磁盘重新加载", None),
    (Command::RevealFile, "打开文件位置", None),
    (Command::Find, "在文档中查找…", Some(ShortcutCommandId::ViewFind)),
    (Command::Replace, "在文档中查找和替换…", Some(ShortcutCommandId::ViewReplace)),
    (Command::SearchFiles, "在文件夹中查找…", Some(ShortcutCommandId::ViewSearchFiles)),
    (Command::Source, "切换源码模式", Some(ShortcutCommandId::ViewToggleSource)),
    (Command::TogglePreviewMode, "切换只读模式", Some(ShortcutCommandId::ViewTogglePreviewMode)),
    (Command::Sidebar, "切换侧边栏", Some(ShortcutCommandId::ViewToggleSidebar)),
    (Command::ShowOutline, "显示大纲", Some(ShortcutCommandId::ViewOutline)),
    (Command::ShowFileList, "显示文档列表", Some(ShortcutCommandId::ViewFileList)),
    (Command::ShowFileTree, "显示文件树", Some(ShortcutCommandId::ViewFileTree)),
    (Command::ToggleStatusBar, "切换状态栏", Some(ShortcutCommandId::ViewToggleStatusBar)),
    (Command::ToggleToolbar, "切换编辑器工具栏", Some(ShortcutCommandId::ViewToggleToolbar)),
    (Command::ToggleFocusMode, "切换专注模式", Some(ShortcutCommandId::ViewToggleFocusMode)),
    (Command::ToggleTypewriterMode, "切换打字机模式", Some(ShortcutCommandId::ViewToggleTypewriterMode)),
    (Command::ZoomIn, "放大", Some(ShortcutCommandId::ViewZoomIn)),
    (Command::ZoomOut, "缩小", Some(ShortcutCommandId::ViewZoomOut)),
    (Command::ZoomReset, "实际大小", Some(ShortcutCommandId::ViewZoomReset)),
    (Command::ToggleView, "切换文件树 / 文件库视图", None),
    (Command::Theme, "切换外观", None),
    (Command::Settings, "偏好设置…", Some(ShortcutCommandId::AppOpenSettings)),
    (Command::CloseWindow, "关闭窗口", Some(ShortcutCommandId::WindowClose)),
    (Command::Picture, "插入图片…", Some(ShortcutCommandId::InsertPicture)),
    (Command::FrontMatter, "插入 YAML 元数据块", None),
    (Command::CodeBlock, "插入代码块", Some(ShortcutCommandId::InsertCodeFence)),
    (Command::MathBlock, "插入公式块", Some(ShortcutCommandId::InsertMathBlock)),
    (Command::CopyMarkdown, "复制为 Markdown", None),
    (Command::CopyHtml, "复制为 HTML 代码", None),
    (Command::CopyPlain, "复制为纯文本", Some(ShortcutCommandId::EditCopyPlain)),
    (Command::PastePlain, "粘贴为纯文本", None),
    (Command::Format(pumice_core::FormatCmd::Bold), "粗体", Some(ShortcutCommandId::FormatBold)),
    (Command::Format(pumice_core::FormatCmd::Italic), "斜体", Some(ShortcutCommandId::FormatItalic)),
    (Command::Format(pumice_core::FormatCmd::Underline), "下划线", Some(ShortcutCommandId::FormatUnderline)),
    (Command::Format(pumice_core::FormatCmd::Code), "行内代码", Some(ShortcutCommandId::FormatInlineCode)),
    (Command::Format(pumice_core::FormatCmd::Strike), "删除线", Some(ShortcutCommandId::FormatStrike)),
    (Command::Format(pumice_core::FormatCmd::Highlight), "高亮", None),
    (Command::Format(pumice_core::FormatCmd::Superscript), "上标", None),
    (Command::Format(pumice_core::FormatCmd::Subscript), "下标", None),
    (Command::Format(pumice_core::FormatCmd::Link), "链接", Some(ShortcutCommandId::FormatInsertLink)),
    (Command::Format(pumice_core::FormatCmd::ClearFormat), "清除格式", Some(ShortcutCommandId::FormatClearFormat)),
    (Command::Format(pumice_core::FormatCmd::Paragraph), "段落", Some(ShortcutCommandId::FormatParagraph)),
    (Command::Format(pumice_core::FormatCmd::PromoteHeading), "提升标题", Some(ShortcutCommandId::FormatPromoteHeading)),
    (Command::Format(pumice_core::FormatCmd::DemoteHeading), "降低标题", Some(ShortcutCommandId::FormatDemoteHeading)),
    (Command::Format(pumice_core::FormatCmd::Quote), "引用", Some(ShortcutCommandId::FormatQuote)),
    (Command::Format(pumice_core::FormatCmd::OrderedList), "有序列表", Some(ShortcutCommandId::FormatOrderedList)),
    (Command::Format(pumice_core::FormatCmd::UnorderedList), "无序列表", Some(ShortcutCommandId::FormatUnorderedList)),
    (Command::Format(pumice_core::FormatCmd::Indent), "增加缩进", Some(ShortcutCommandId::FormatIndent)),
    (Command::Format(pumice_core::FormatCmd::Outdent), "减少缩进", Some(ShortcutCommandId::FormatOutdent)),
    (Command::Format(pumice_core::FormatCmd::Table), "表格", Some(ShortcutCommandId::InsertTable)),
    (Command::Format(pumice_core::FormatCmd::InsertFootnote), "插入脚注", None),
    (Command::Format(pumice_core::FormatCmd::InsertLinkReference), "插入链接引用", None),
    (Command::Format(pumice_core::FormatCmd::InsertToc), "插入内容目录", None),
    (Command::Format(pumice_core::FormatCmd::Heading(1)), "1 级标题", Some(ShortcutCommandId::FormatHeading1)),
    (Command::Format(pumice_core::FormatCmd::Heading(2)), "2 级标题", Some(ShortcutCommandId::FormatHeading2)),
    (Command::Format(pumice_core::FormatCmd::Heading(3)), "3 级标题", Some(ShortcutCommandId::FormatHeading3)),
    (Command::Format(pumice_core::FormatCmd::Heading(4)), "4 级标题", Some(ShortcutCommandId::FormatHeading4)),
    (Command::Format(pumice_core::FormatCmd::Heading(5)), "5 级标题", Some(ShortcutCommandId::FormatHeading5)),
    (Command::Format(pumice_core::FormatCmd::Heading(6)), "6 级标题", Some(ShortcutCommandId::FormatHeading6)),
    (Command::TableSource, "切换表格源码", None),
];

pub struct PaletteState {
    pub open: bool,
    pub cursor: usize,
    pub gen_id: usize,
    pub field: Entity<Field>,
    last_field_version: u64,
    pub scroll: SmoothScrollHandle,
    _sub: Subscription,
}

impl PaletteState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let field = cx.new(|cx| Field::new("", cx).placeholder("输入命令…").plain().large());
        let initial_version = field.read(cx).content_version();
        let sub = cx.observe(&field, |this, field, cx| {
            let ver = field.read(cx).content_version();
            // 仅在输入文本实际改变时重置选中条，避免 530ms 光标闪烁把方向键选中的命令弹回第 0 项。
            if this.palette.last_field_version != ver {
                this.palette.last_field_version = ver;
                this.palette.cursor = 0;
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
            _sub: sub,
        }
    }

    pub fn filtered_items(
        &self,
        cx: &App,
    ) -> Vec<(Command, &'static str, Option<ShortcutCommandId>)> {
        let query = self.field.read(cx).text().to_lowercase();
        COMMANDS
            .iter()
            .copied()
            .filter(|(_, name, _)| query.is_empty() || name.to_lowercase().contains(&query))
            .collect()
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        if self.open {
            return;
        }
        self.gen_id += 1;
        self.open = true;
        self.cursor = 0;
        self.scroll.reset();
        self.field.update(cx, |f, cx| f.set("", cx));
        self.last_field_version = self.field.read(cx).content_version();
        self.field.read(cx).focus().focus(window);
    }

    pub fn close(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.scroll.reset();
        self.field.update(cx, |f, cx| f.set("", cx));
        true
    }

    pub fn move_cursor(&mut self, delta: isize, cx: &App) -> bool {
        let count = self.filtered_items(cx).len();
        if count == 0 {
            return false;
        }
        let cursor = self.cursor.min(count - 1) as isize + delta;
        self.cursor = cursor.clamp(0, count as isize - 1) as usize;
        true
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
        let items = self.filtered_items(cx);
        let active_cursor = self.cursor.min(items.len().saturating_sub(1));
        let owner_dismiss = entity.clone();
        let owner_keys = entity.clone();

        // 10 条完整命令：10*34 + 9*2 + 上下 8*2 = 374px，消除底部半行截断。
        let mut list = div()
            .id("palette-list")
            .max_h(px(374.))
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(2.));

        if items.is_empty() {
            list = list.child(EmptyState::new("没有匹配的命令").padding(16., 28.));
        } else {
            for (idx, (cmd, name, shortcut_id)) in items.into_iter().enumerate() {
                let selected = idx == active_cursor;
                let owner_exec = entity.clone();
                let shortcut = shortcut_id.and_then(|id| cx.shortcut_display(id));
                list = list.child(
                    ListRow::new(("palette-item", idx))
                        .height(34.)
                        .padding(10., 0.)
                        .gap(10.)
                        .radius(8.)
                        .active(selected)
                        .on_click(move |_, window, cx| {
                            owner_exec.update(cx, |this, cx| this.execute_command(cmd, window, cx));
                        })
                        .child(
                            div()
                                .w(px(18.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icons::icon(
                                    command_icon(cmd),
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
                                .text_size(px(13.))
                                .when(selected, |el| el.font_weight(FontWeight::MEDIUM))
                                .text_color(theme.text.primary)
                                .truncate()
                                .child(name),
                        )
                        .when_some(shortcut, |el, shortcut| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .font_family(theme.mono())
                                    .text_color(theme.text.muted)
                                    .child(shortcut),
                            )
                        }),
                );
            }
        }

        let card = div()
            .id("palette-card")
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
                            if this.palette.move_cursor(-1, cx) {
                                cx.notify();
                            }
                        });
                        cx.stop_propagation();
                    }
                    "down" => {
                        owner_keys.update(cx, |this, cx| {
                            if this.palette.move_cursor(1, cx) {
                                cx.notify();
                            }
                        });
                        cx.stop_propagation();
                    }
                    "enter" => {
                        owner_keys.update(cx, |this, cx| this.run_palette(window, cx));
                        cx.stop_propagation();
                    }
                    "escape" => {
                        owner_keys.update(cx, |this, cx| this.close_palette(window, cx));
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
            ("palette-anim", self.gen_id),
            -10.,
            anim::OVERLAY,
        );

        Some(
            Backdrop::scrim("palette-backdrop", move |window, cx| {
                owner_dismiss.update(cx, |this, cx| this.close_palette(window, cx));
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

fn command_icon(command: Command) -> &'static str {
    match command {
        Command::New => icons::PLUS,
        Command::NewWindow => icons::NEW_WINDOW,
        Command::Open | Command::RevealFile => icons::FOLDER_OPEN,
        Command::OpenFolder => icons::FOLDER,
        Command::QuickOpen | Command::Find | Command::SearchFiles => icons::SEARCH,
        Command::Replace => icons::REPLACE,
        Command::Save => icons::SAVE,
        Command::SaveAs => icons::SAVE_AS,
        Command::Rename => icons::RENAME,
        Command::ReloadFromDisk => icons::REFRESH,
        Command::Source | Command::CodeBlock | Command::MathBlock | Command::TableSource => icons::MODE,
        Command::TogglePreviewMode => icons::EYE,
        Command::Sidebar => icons::SIDEBAR,
        Command::ShowOutline => icons::OUTLINE,
        Command::ShowFileList => icons::FILE_LIST,
        Command::ShowFileTree => icons::FILE_TREE,
        Command::ToggleStatusBar
        | Command::ToggleToolbar
        | Command::ToggleFocusMode
        | Command::ToggleTypewriterMode => icons::APPEARANCE,
        Command::ZoomIn | Command::ZoomOut | Command::ZoomReset => icons::APPEARANCE,
        Command::ToggleView => icons::FILE_LIST,
        Command::Theme => icons::SUN,
        Command::Settings => icons::SETTINGS,
        Command::CloseWindow => icons::CLOSE,
        Command::Picture => icons::FILE,
        Command::FrontMatter => icons::FILE,
        Command::CopyMarkdown | Command::CopyHtml | Command::CopyPlain => icons::COPY,
        Command::PastePlain => icons::PASTE,
        Command::Format(_) => icons::MODE,
    }
}
