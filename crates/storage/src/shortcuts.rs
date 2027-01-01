//! 快捷键配置持久化 DTO、命令目录、Windows/GPUI 键位规范化、合法性校验与冲突消解。

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};

use serde::{Deserialize, Serialize};

/// 单条命令允许绑定的最大快捷键数量。
pub const MAX_KEYS_PER_COMMAND: usize = 3;

/// 快捷键生效作用域（全局与编辑器在编辑态会同时生效，因此冲突判定跨两者交叉进行）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutScope {
    Global,
    Editor,
}

/// 快捷键设置页的 6 个分组卡片。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutGroup {
    FileWindow,
    ViewSearch,
    EditClipboard,
    HeadingParagraph,
    InlineFormat,
    InsertBlock,
}

impl ShortcutGroup {
    pub const ALL: [Self; 6] = [
        Self::FileWindow,
        Self::ViewSearch,
        Self::EditClipboard,
        Self::HeadingParagraph,
        Self::InlineFormat,
        Self::InsertBlock,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::FileWindow => "文件与窗口",
            Self::ViewSearch => "视图与查找",
            Self::EditClipboard => "编辑与剪贴板",
            Self::HeadingParagraph => "标题与段落",
            Self::InlineFormat => "行内格式",
            Self::InsertBlock => "插入与块级",
        }
    }
}

/// 全部 62 项可自定义功能命令的强类型标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ShortcutCommandId {
    // 文件与窗口
    FileNew,
    FileNewWindow,
    FileOpen,
    FileOpenFolder,
    FileQuickOpen,
    FileSave,
    FileSaveAs,
    FileToggleMenu,
    AppOpenSettings,
    WindowClose,
    // 视图与查找
    ViewToggleMenu,
    ViewToggleSource,
    ViewToggleSidebar,
    ViewOutline,
    ViewFileList,
    ViewFileTree,
    ViewFind,
    ViewReplace,
    ViewSearchFiles,
    ViewPalette,
    ViewZoomIn,
    ViewZoomOut,
    ViewZoomReset,
    ViewToggleStatusBar,
    ViewToggleToolbar,
    ViewToggleFocusMode,
    ViewToggleTypewriterMode,
    ViewTogglePreviewMode,
    // 编辑与剪贴板
    EditUndo,
    EditRedo,
    EditCopy,
    EditCopyPlain,
    EditCut,
    EditPaste,
    EditSelectAll,
    // 标题与段落
    FormatParagraph,
    FormatHeading1,
    FormatHeading2,
    FormatHeading3,
    FormatHeading4,
    FormatHeading5,
    FormatHeading6,
    FormatPromoteHeading,
    FormatDemoteHeading,
    // 行内格式
    FormatBold,
    FormatItalic,
    FormatUnderline,
    FormatInlineCode,
    FormatStrike,
    FormatInsertLink,
    FormatClearFormat,
    // 插入与块级
    InsertPicture,
    InsertTable,
    InsertCodeFence,
    InsertMathBlock,
    FormatQuote,
    FormatOrderedList,
    FormatUnorderedList,
    FormatIndent,
    FormatOutdent,
    EditExitCodeBlock,
    TableDeleteRow,
}

impl ShortcutCommandId {
    /// 返回写入 `settings.json` 的稳定字符串键。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FileNew => "file.new",
            Self::FileNewWindow => "file.new_window",
            Self::FileOpen => "file.open",
            Self::FileOpenFolder => "file.open_folder",
            Self::FileQuickOpen => "file.quick_open",
            Self::FileSave => "file.save",
            Self::FileSaveAs => "file.save_as",
            Self::FileToggleMenu => "file.toggle_menu",
            Self::AppOpenSettings => "app.open_settings",
            Self::WindowClose => "window.close",
            Self::ViewToggleMenu => "view.toggle_menu",
            Self::ViewToggleSource => "view.toggle_source",
            Self::ViewToggleSidebar => "view.toggle_sidebar",
            Self::ViewOutline => "view.outline",
            Self::ViewFileList => "view.file_list",
            Self::ViewFileTree => "view.file_tree",
            Self::ViewFind => "view.find",
            Self::ViewReplace => "view.replace",
            Self::ViewSearchFiles => "view.search_files",
            Self::ViewPalette => "view.palette",
            Self::ViewZoomIn => "view.zoom_in",
            Self::ViewZoomOut => "view.zoom_out",
            Self::ViewZoomReset => "view.zoom_reset",
            Self::ViewToggleStatusBar => "view.toggle_status_bar",
            Self::ViewToggleToolbar => "view.toggle_toolbar",
            Self::ViewToggleFocusMode => "view.toggle_focus_mode",
            Self::ViewToggleTypewriterMode => "view.toggle_typewriter_mode",
            Self::ViewTogglePreviewMode => "view.toggle_preview_mode",
            Self::EditUndo => "edit.undo",
            Self::EditRedo => "edit.redo",
            Self::EditCopy => "edit.copy",
            Self::EditCopyPlain => "edit.copy_plain",
            Self::EditCut => "edit.cut",
            Self::EditPaste => "edit.paste",
            Self::EditSelectAll => "edit.select_all",
            Self::FormatParagraph => "format.paragraph",
            Self::FormatHeading1 => "format.heading_1",
            Self::FormatHeading2 => "format.heading_2",
            Self::FormatHeading3 => "format.heading_3",
            Self::FormatHeading4 => "format.heading_4",
            Self::FormatHeading5 => "format.heading_5",
            Self::FormatHeading6 => "format.heading_6",
            Self::FormatPromoteHeading => "format.promote_heading",
            Self::FormatDemoteHeading => "format.demote_heading",
            Self::FormatBold => "format.bold",
            Self::FormatItalic => "format.italic",
            Self::FormatUnderline => "format.underline",
            Self::FormatInlineCode => "format.inline_code",
            Self::FormatStrike => "format.strike",
            Self::FormatInsertLink => "format.insert_link",
            Self::FormatClearFormat => "format.clear_format",
            Self::InsertPicture => "insert.picture",
            Self::InsertTable => "insert.table",
            Self::InsertCodeFence => "insert.code_fence",
            Self::InsertMathBlock => "insert.math_block",
            Self::FormatQuote => "format.quote",
            Self::FormatOrderedList => "format.ordered_list",
            Self::FormatUnorderedList => "format.unordered_list",
            Self::FormatIndent => "format.indent",
            Self::FormatOutdent => "format.outdent",
            Self::EditExitCodeBlock => "edit.exit_code_block",
            Self::TableDeleteRow => "table.delete_row",
        }
    }

    /// 按持久化字符串键反查强类型命令标识。
    pub fn from_id(id: &str) -> Option<Self> {
        SHORTCUT_CATALOG
            .iter()
            .find(|meta| meta.id.as_str() == id)
            .map(|meta| meta.id)
    }

    /// 返回该命令对应的静态元数据。
    pub fn meta(self) -> &'static ShortcutCommandMeta {
        SHORTCUT_CATALOG
            .iter()
            .find(|meta| meta.id == self)
            .expect("ShortcutCommandId 必须在 SHORTCUT_CATALOG 中注册")
    }
}

/// 单条快捷键命令的静态元数据。
#[derive(Clone, Copy, Debug)]
pub struct ShortcutCommandMeta {
    pub id: ShortcutCommandId,
    pub group: ShortcutGroup,
    pub title: &'static str,
    pub keywords: &'static [&'static str],
    pub scope: ShortcutScope,
    pub default_keys: &'static [&'static str],
}

/// 全部 62 项可自定义快捷键命令的规范有序目录。
/// 默认键位以 Windows 版 Typora 1.14.18 的对应命令为准，未确认的命令默认留空。
pub const SHORTCUT_CATALOG: &[ShortcutCommandMeta] = &[
    // ── 文件与窗口 ──
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileNew,
        group: ShortcutGroup::FileWindow,
        title: "新建文档",
        keywords: &["new", "file", "document", "新建", "空白文档"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-n"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileNewWindow,
        group: ShortcutGroup::FileWindow,
        title: "新建窗口",
        keywords: &["new window", "window", "窗口"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-n"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileOpen,
        group: ShortcutGroup::FileWindow,
        title: "打开文件",
        keywords: &["open", "file", "打开"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-o"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileOpenFolder,
        group: ShortcutGroup::FileWindow,
        title: "打开文件夹",
        keywords: &["open folder", "directory", "folder", "目录", "文件夹"],
        scope: ShortcutScope::Global,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileQuickOpen,
        group: ShortcutGroup::FileWindow,
        title: "快速打开",
        keywords: &["quick open", "jump", "switch", "快速", "切换文件"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-p"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileSave,
        group: ShortcutGroup::FileWindow,
        title: "保存",
        keywords: &["save", "write", "保存"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-s"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileSaveAs,
        group: ShortcutGroup::FileWindow,
        title: "另存为",
        keywords: &["save as", "export", "另存为"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-s"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FileToggleMenu,
        group: ShortcutGroup::FileWindow,
        title: "打开文件菜单",
        keywords: &["file menu", "menu", "文件菜单"],
        scope: ShortcutScope::Global,
        default_keys: &["alt-f"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::AppOpenSettings,
        group: ShortcutGroup::FileWindow,
        title: "偏好设置",
        keywords: &["settings", "preferences", "config", "设置", "偏好"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-,"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::WindowClose,
        group: ShortcutGroup::FileWindow,
        title: "关闭窗口",
        keywords: &["close window", "close", "quit", "关闭"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-w"],
    },
    // ── 视图与查找 ──
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleMenu,
        group: ShortcutGroup::ViewSearch,
        title: "打开视图菜单",
        keywords: &["view menu", "menu", "视图菜单", "视图"],
        scope: ShortcutScope::Global,
        default_keys: &["alt-v"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleSource,
        group: ShortcutGroup::ViewSearch,
        title: "切换源码模式",
        keywords: &["source mode", "live", "markdown", "源码", "实时"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-/"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleSidebar,
        group: ShortcutGroup::ViewSearch,
        title: "切换侧边栏",
        keywords: &["sidebar", "outline", "tree", "侧边栏", "大纲", "目录"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-l"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewOutline,
        group: ShortcutGroup::ViewSearch,
        title: "显示大纲",
        keywords: &["outline", "toc", "headings", "大纲", "目录", "标题"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-1"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewFileList,
        group: ShortcutGroup::ViewSearch,
        title: "显示文档列表",
        keywords: &["file list", "library", "articles", "文档列表", "文件列表", "文件库"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-2"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewFileTree,
        group: ShortcutGroup::ViewSearch,
        title: "显示文件树",
        keywords: &["file tree", "tree", "explorer", "文件树", "目录树"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-3"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewFind,
        group: ShortcutGroup::ViewSearch,
        title: "在文档中查找",
        keywords: &["find", "search", "查找", "搜索"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-f"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewReplace,
        group: ShortcutGroup::ViewSearch,
        title: "查找和替换",
        keywords: &["replace", "find and replace", "substitute", "替换", "查找替换", "查找和替换"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-h"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewSearchFiles,
        group: ShortcutGroup::ViewSearch,
        title: "在文件夹中查找",
        keywords: &["search files", "global search", "grep", "跨文件", "文件夹查找"],
        scope: ShortcutScope::Global,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewPalette,
        group: ShortcutGroup::ViewSearch,
        title: "命令面板",
        keywords: &["command palette", "palette", "commands", "命令"],
        scope: ShortcutScope::Global,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewZoomIn,
        group: ShortcutGroup::ViewSearch,
        title: "放大",
        keywords: &["zoom in", "scale", "放大", "缩放"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-="],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewZoomOut,
        group: ShortcutGroup::ViewSearch,
        title: "缩小",
        keywords: &["zoom out", "scale", "缩小", "缩放"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift--"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewZoomReset,
        group: ShortcutGroup::ViewSearch,
        title: "实际大小",
        keywords: &["zoom reset", "100%", "reset zoom", "重置缩放", "实际大小"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-0"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleStatusBar,
        group: ShortcutGroup::ViewSearch,
        title: "切换状态栏",
        keywords: &["status bar", "footer", "状态栏", "底栏"],
        scope: ShortcutScope::Global,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleToolbar,
        group: ShortcutGroup::ViewSearch,
        title: "切换编辑器工具栏",
        keywords: &["toolbar", "format bar", "工具栏", "格式栏"],
        scope: ShortcutScope::Global,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleFocusMode,
        group: ShortcutGroup::ViewSearch,
        title: "切换专注模式",
        keywords: &["focus", "focus mode", "专注", "专注模式", "f8"],
        scope: ShortcutScope::Global,
        default_keys: &["f8"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewToggleTypewriterMode,
        group: ShortcutGroup::ViewSearch,
        title: "切换打字机模式",
        keywords: &["typewriter", "typewriter mode", "打字机", "打字机模式", "居中", "f9"],
        scope: ShortcutScope::Global,
        default_keys: &["f9"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::ViewTogglePreviewMode,
        group: ShortcutGroup::ViewSearch,
        title: "切换只读模式",
        keywords: &["preview", "readonly", "read only", "预览", "只读", "阅读"],
        scope: ShortcutScope::Global,
        default_keys: &[],
    },
    // ── 编辑与剪贴板 ──
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditUndo,
        group: ShortcutGroup::EditClipboard,
        title: "撤销",
        keywords: &["undo", "撤销"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-z"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditRedo,
        group: ShortcutGroup::EditClipboard,
        title: "重做",
        keywords: &["redo", "重做", "恢复"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-y", "ctrl-shift-z"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditCopy,
        group: ShortcutGroup::EditClipboard,
        title: "复制",
        keywords: &["copy", "复制"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-c"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditCopyPlain,
        group: ShortcutGroup::EditClipboard,
        title: "复制为纯文本",
        keywords: &["copy plain text", "plain", "纯文本"],
        scope: ShortcutScope::Editor,
        // Typora 的 Ctrl+Shift+C 对应「复制为 Markdown」。
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditCut,
        group: ShortcutGroup::EditClipboard,
        title: "剪切",
        keywords: &["cut", "剪切"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-x"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditPaste,
        group: ShortcutGroup::EditClipboard,
        title: "粘贴",
        keywords: &["paste", "粘贴"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-v"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditSelectAll,
        group: ShortcutGroup::EditClipboard,
        title: "全选",
        keywords: &["select all", "全选"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-a"],
    },
    // ── 标题与段落 ──
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatParagraph,
        group: ShortcutGroup::HeadingParagraph,
        title: "段落",
        keywords: &["paragraph", "normal", "正文", "段落"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-0"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatHeading1,
        group: ShortcutGroup::HeadingParagraph,
        title: "1 级标题",
        keywords: &["h1", "heading 1", "一级标题", "标题"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-1"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatHeading2,
        group: ShortcutGroup::HeadingParagraph,
        title: "2 级标题",
        keywords: &["h2", "heading 2", "二级标题", "标题"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-2"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatHeading3,
        group: ShortcutGroup::HeadingParagraph,
        title: "3 级标题",
        keywords: &["h3", "heading 3", "三级标题", "标题"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-3"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatHeading4,
        group: ShortcutGroup::HeadingParagraph,
        title: "4 级标题",
        keywords: &["h4", "heading 4", "四级标题", "标题"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-4"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatHeading5,
        group: ShortcutGroup::HeadingParagraph,
        title: "5 级标题",
        keywords: &["h5", "heading 5", "五级标题", "标题"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-5"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatHeading6,
        group: ShortcutGroup::HeadingParagraph,
        title: "6 级标题",
        keywords: &["h6", "heading 6", "六级标题", "标题"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-6"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatPromoteHeading,
        group: ShortcutGroup::HeadingParagraph,
        title: "提升标题",
        keywords: &["promote heading", "upgrade", "提升", "标题级别"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-="],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatDemoteHeading,
        group: ShortcutGroup::HeadingParagraph,
        title: "降低标题",
        keywords: &["demote heading", "downgrade", "降低", "标题级别"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl--"],
    },
    // ── 行内格式 ──
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatBold,
        group: ShortcutGroup::InlineFormat,
        title: "粗体",
        keywords: &["bold", "strong", "加粗", "粗体"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-b"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatItalic,
        group: ShortcutGroup::InlineFormat,
        title: "斜体",
        keywords: &["italic", "em", "斜体"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-i"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatUnderline,
        group: ShortcutGroup::InlineFormat,
        title: "下划线",
        keywords: &["underline", "下划线"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-u"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatInlineCode,
        group: ShortcutGroup::InlineFormat,
        title: "行内代码",
        keywords: &["inline code", "code", "backtick", "代码"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-`"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatStrike,
        group: ShortcutGroup::InlineFormat,
        title: "删除线",
        keywords: &["strikethrough", "strike", "del", "删除线"],
        scope: ShortcutScope::Editor,
        default_keys: &["alt-shift-5"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatInsertLink,
        group: ShortcutGroup::InlineFormat,
        title: "链接",
        keywords: &["link", "hyperlink", "url", "超链接", "链接"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-k"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatClearFormat,
        group: ShortcutGroup::InlineFormat,
        title: "清除格式",
        keywords: &["clear format", "reset style", "清除", "格式"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-\\"],
    },
    // ── 插入与块级 ──
    ShortcutCommandMeta {
        id: ShortcutCommandId::InsertPicture,
        group: ShortcutGroup::InsertBlock,
        title: "插入图片",
        keywords: &["insert image", "picture", "image", "图片", "图像"],
        scope: ShortcutScope::Global,
        default_keys: &["ctrl-shift-i"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::InsertTable,
        group: ShortcutGroup::InsertBlock,
        title: "插入表格",
        keywords: &["table", "grid", "表格"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-t"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::InsertCodeFence,
        group: ShortcutGroup::InsertBlock,
        title: "插入代码块",
        keywords: &["code block", "fence", "代码块", "围栏"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-k"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::InsertMathBlock,
        group: ShortcutGroup::InsertBlock,
        title: "插入公式块",
        keywords: &["math", "latex", "formula", "公式", "数学"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-m"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatQuote,
        group: ShortcutGroup::InsertBlock,
        title: "引用",
        keywords: &["quote", "blockquote", "引用"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-q"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatOrderedList,
        group: ShortcutGroup::InsertBlock,
        title: "有序列表",
        keywords: &["ordered list", "ol", "list", "编号列表", "有序"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-["],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatUnorderedList,
        group: ShortcutGroup::InsertBlock,
        title: "无序列表",
        keywords: &["unordered list", "ul", "bullet", "list", "项目符号", "无序"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-]"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatIndent,
        group: ShortcutGroup::InsertBlock,
        title: "增加缩进",
        keywords: &["indent", "more indent", "list", "增加缩进", "缩进", "列表缩进"],
        scope: ShortcutScope::Editor,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::FormatOutdent,
        group: ShortcutGroup::InsertBlock,
        title: "减少缩进",
        keywords: &["outdent", "less indent", "dedent", "list", "减少缩进", "反缩进", "取消缩进", "列表缩进"],
        scope: ShortcutScope::Editor,
        default_keys: &[],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::EditExitCodeBlock,
        group: ShortcutGroup::InsertBlock,
        title: "项内分段 / 退出代码块 / 表格插行",
        keywords: &[
            "exit code block",
            "subparagraph",
            "table row",
            "项内分段",
            "子段",
            "代码块",
            "表格",
            "插行",
        ],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-enter"],
    },
    ShortcutCommandMeta {
        id: ShortcutCommandId::TableDeleteRow,
        group: ShortcutGroup::InsertBlock,
        title: "表格删除当前行",
        keywords: &["delete table row", "table", "删行", "表格"],
        scope: ShortcutScope::Editor,
        default_keys: &["ctrl-shift-backspace"],
    },
];

/// 按分组列出命令元数据。
pub fn commands_in_group(group: ShortcutGroup) -> impl Iterator<Item = &'static ShortcutCommandMeta> {
    SHORTCUT_CATALOG.iter().filter(move |m| m.group == group)
}

/// 持久化差异覆盖表（仅写入与默认绑定不同的命令；空数组 `[]` 表示显式“无快捷键”）。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ShortcutSettings {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, Vec<String>>,
}

/// 快捷键录制与校验错误类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutValidationError {
    Empty,
    ModifierOnly,
    UnsupportedModifier,
    ReservedEscape,
    ReservedAltF4,
    ReservedEditorNav,
    RequiresModifierForTypingKey,
    RequiresModifierForNavKey,
    UnsupportedKey,
    DuplicateInSameCommand,
    MaxKeysReached,
}

impl ShortcutValidationError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Empty => "请按下有效的快捷键组合",
            Self::ModifierOnly => "请继续按下主键",
            Self::UnsupportedModifier => "不支持包含 Win 或 Fn 键的快捷键",
            Self::ReservedEscape => "Esc 为系统取消键，不可绑定",
            Self::ReservedAltF4 => "Alt+F4 为系统关闭窗口保留键，不可绑定",
            Self::ReservedEditorNav => "Ctrl+Home / Ctrl+End 为编辑器导航保留键，不可绑定",
            Self::RequiresModifierForTypingKey => {
                "普通字符键必须搭配 Ctrl 或 Alt 使用，避免影响编辑区打字"
            }
            Self::RequiresModifierForNavKey => {
                "该按键为系统或编辑导航保留键，需搭配 Ctrl 或 Alt 组合使用"
            }
            Self::UnsupportedKey => "不支持该按键",
            Self::DuplicateInSameCommand => "当前命令已绑定此快捷键",
            Self::MaxKeysReached => "每条命令最多绑定 3 个快捷键",
        }
    }
}

impl fmt::Display for ShortcutValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// 判断给定键名是否为单独的修饰键（含 GPUI 抬起合成键名）。
pub fn is_modifier_only_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "shift"
            | "control"
            | "ctrl"
            | "alt"
            | "platform"
            | "win"
            | "super"
            | "cmd"
            | "meta"
            | "function"
            | "fn"
    )
}

/// 格式化仅按住修饰键时的实时录制预览（例如 `"Ctrl + Shift + …"`）。
pub fn format_modifiers_preview(ctrl: bool, alt: bool, shift: bool) -> Option<String> {
    let mut parts: Vec<&'static str> = Vec::with_capacity(3);
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("{} + …", parts.join(" + ")))
    }
}

/// 将 US 标准键盘 Shift 上档符号还原为基础物理键，消除 GPUI Windows `get_shifted_key` 消去 `shift` 带来的歧义。
fn unshift_us_char(ch: char) -> Option<char> {
    match ch {
        '~' => Some('`'),
        '!' => Some('1'),
        '@' => Some('2'),
        '#' => Some('3'),
        '$' => Some('4'),
        '%' => Some('5'),
        '^' => Some('6'),
        '&' => Some('7'),
        '*' => Some('8'),
        '(' => Some('9'),
        ')' => Some('0'),
        '_' => Some('-'),
        '+' => Some('='),
        '{' => Some('['),
        '}' => Some(']'),
        '|' => Some('\\'),
        ':' => Some(';'),
        '"' => Some('\''),
        '<' => Some(','),
        '>' => Some('.'),
        '?' => Some('/'),
        _ => None,
    }
}

fn is_typing_base_key(key: &str) -> bool {
    if key.len() != 1 {
        return false;
    }
    let ch = key.as_bytes()[0] as char;
    ch.is_ascii_lowercase()
        || ch.is_ascii_digit()
        || matches!(
            ch,
            '`' | '-' | '=' | '[' | ']' | '\\' | ';' | '\'' | ',' | '.' | '/'
        )
}

fn is_function_key(key: &str) -> bool {
    matches!(
        key,
        "f1" | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
    )
}

fn is_nav_or_edit_key(key: &str) -> bool {
    matches!(
        key,
        "enter"
            | "backspace"
            | "delete"
            | "tab"
            | "space"
            | "insert"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "up"
            | "down"
            | "left"
            | "right"
    )
}

fn canonicalize_base_key(raw_key: &str) -> Result<(bool, String), ShortcutValidationError> {
    if raw_key == " " {
        return Ok((false, "space".to_owned()));
    }
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return Err(ShortcutValidationError::Empty);
    }
    if is_modifier_only_key(trimmed) {
        return Err(ShortcutValidationError::ModifierOnly);
    }

    let mut chars = trimmed.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if let Some(base) = unshift_us_char(ch) {
            return Ok((true, base.to_string()));
        }
        if ch.is_ascii_alphabetic() {
            return Ok((false, ch.to_ascii_lowercase().to_string()));
        }
        if ch.is_ascii_digit()
            || matches!(
                ch,
                '`' | '-' | '=' | '[' | ']' | '\\' | ';' | '\'' | ',' | '.' | '/'
            )
        {
            return Ok((false, ch.to_string()));
        }
        return Err(ShortcutValidationError::UnsupportedKey);
    }

    let lower = trimmed.to_ascii_lowercase();
    let normalized = match lower.as_str() {
        "enter" | "return" => "enter",
        "backspace" => "backspace",
        "delete" | "del" => "delete",
        "tab" => "tab",
        "space" => "space",
        "escape" | "esc" => "escape",
        "insert" | "ins" => "insert",
        "home" => "home",
        "end" => "end",
        "pageup" | "pgup" => "pageup",
        "pagedown" | "pgdn" => "pagedown",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        s if is_function_key(s) => s,
        _ => return Err(ShortcutValidationError::UnsupportedKey),
    };
    Ok((false, normalized.to_owned()))
}

/// 规范化并校验单次按键事件（修饰键 + 键名），输出 GPUI 规范串 `[ctrl-][alt-][shift-]<base_key>`。
pub fn normalize_keystroke(
    ctrl: bool,
    alt: bool,
    shift: bool,
    platform: bool,
    function: bool,
    raw_key: &str,
) -> Result<String, ShortcutValidationError> {
    if platform || function {
        return Err(ShortcutValidationError::UnsupportedModifier);
    }
    let (implied_shift, base_key) = canonicalize_base_key(raw_key)?;
    let shift = shift || implied_shift;

    if base_key == "escape" {
        return Err(ShortcutValidationError::ReservedEscape);
    }
    if alt && !ctrl && !shift && base_key == "f4" {
        return Err(ShortcutValidationError::ReservedAltF4);
    }
    if ctrl && !alt && !shift && (base_key == "home" || base_key == "end") {
        return Err(ShortcutValidationError::ReservedEditorNav);
    }

    if is_function_key(&base_key) {
        // F1–F12 单键与组合键均允许（Alt+F4 已在上方拦截）。
    } else if is_typing_base_key(&base_key) {
        if !ctrl && !alt {
            return Err(ShortcutValidationError::RequiresModifierForTypingKey);
        }
    } else if is_nav_or_edit_key(&base_key) {
        if !ctrl && !alt {
            return Err(ShortcutValidationError::RequiresModifierForNavKey);
        }
    } else {
        return Err(ShortcutValidationError::UnsupportedKey);
    }

    let mut out = String::with_capacity(24);
    if ctrl {
        out.push_str("ctrl-");
    }
    if alt {
        out.push_str("alt-");
    }
    if shift {
        out.push_str("shift-");
    }
    out.push_str(&base_key);
    Ok(out)
}

/// 解析并规范化持久化或文本输入的快捷键字符串（同时兼容 `-` 与 `+` 修饰分隔符）。
pub fn normalize_shortcut_str(raw: &str) -> Result<String, ShortcutValidationError> {
    let mut rest = raw.trim();
    if rest.is_empty() {
        return Err(ShortcutValidationError::Empty);
    }

    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut platform = false;
    let mut function = false;

    loop {
        let Some((prefix, next_rest)) = strip_modifier_prefix(rest) else {
            break;
        };
        match prefix {
            "ctrl" | "control" | "secondary" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "win" | "super" | "cmd" | "meta" | "platform" => platform = true,
            "fn" | "function" => function = true,
            _ => break,
        }
        rest = next_rest;
    }

    normalize_keystroke(ctrl, alt, shift, platform, function, rest)
}

fn strip_modifier_prefix(input: &str) -> Option<(&'static str, &str)> {
    const MODS: &[&str] = &[
        "secondary",
        "platform",
        "function",
        "control",
        "shift",
        "super",
        "ctrl",
        "meta",
        "alt",
        "win",
        "cmd",
        "fn",
    ];
    let bytes = input.as_bytes();
    for &m in MODS {
        let len = m.len();
        if bytes.len() > len + 1
            && bytes[..len].eq_ignore_ascii_case(m.as_bytes())
            && (bytes[len] == b'-' || bytes[len] == b'+')
        {
            let after = input[len + 1..].trim_start();
            if !after.is_empty() {
                return Some((m, after));
            }
        }
    }
    None
}

/// 将规范键位串格式化为 Windows 习惯的界面展示文本（如 `"ctrl-shift-="` → `"Ctrl+Shift+="`）。
pub fn format_shortcut_display(canonical: &str) -> String {
    let mut rest = canonical.trim();
    let mut parts: Vec<String> = Vec::with_capacity(4);
    loop {
        let Some((prefix, next_rest)) = strip_modifier_prefix(rest) else {
            break;
        };
        let label = match prefix {
            "ctrl" | "control" | "secondary" => "Ctrl",
            "alt" => "Alt",
            "shift" => "Shift",
            "win" | "super" | "cmd" | "meta" | "platform" => "Win",
            "fn" | "function" => "Fn",
            _ => break,
        };
        parts.push(label.to_owned());
        rest = next_rest;
    }

    let key_label = match rest.to_ascii_lowercase().as_str() {
        "enter" => "Enter".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Del".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "escape" => "Esc".to_owned(),
        "insert" => "Ins".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PgUp".to_owned(),
        "pagedown" => "PgDn".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        s if is_function_key(s) => s.to_ascii_uppercase(),
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_lowercase() => s.to_ascii_uppercase(),
        _ => rest.to_owned(),
    };
    if !key_label.is_empty() {
        parts.push(key_label);
    }
    parts.join("+")
}

/// 经过加载清洗与冲突消解后的运行期生效快捷键表（全应用单一数据源）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedShortcuts {
    bindings: HashMap<ShortcutCommandId, Vec<String>>,
}

impl Default for ResolvedShortcuts {
    fn default() -> Self {
        Self::from_settings(&ShortcutSettings::default())
    }
}

impl ResolvedShortcuts {
    /// 从持久化差异表解析生效快捷键，对未知命令、非法键位与跨命令冲突自动容错清洗。
    pub fn from_settings(settings: &ShortcutSettings) -> Self {
        let mut bindings: HashMap<ShortcutCommandId, Vec<String>> =
            HashMap::with_capacity(SHORTCUT_CATALOG.len());
        let mut used_keys: HashMap<String, ShortcutCommandId> = HashMap::new();
        let mut explicit_cmds: HashMap<ShortcutCommandId, Vec<String>> = HashMap::new();

        // 1. 先应用用户显式覆写（按 BTreeMap 字典序保证确定性；显式项优先于未覆写默认项）。
        for (raw_id, raw_keys) in &settings.overrides {
            let Some(cmd_id) = ShortcutCommandId::from_id(raw_id) else {
                continue;
            };
            let mut cleaned: Vec<String> = Vec::new();
            for raw_key in raw_keys {
                if cleaned.len() >= MAX_KEYS_PER_COMMAND {
                    break;
                }
                let Ok(canonical) = normalize_shortcut_str(raw_key) else {
                    continue;
                };
                if cleaned.contains(&canonical) || used_keys.contains_key(&canonical) {
                    continue;
                }
                used_keys.insert(canonical.clone(), cmd_id);
                cleaned.push(canonical);
            }
            explicit_cmds.insert(cmd_id, cleaned);
        }

        // 2. 填充目录全量命令：已显式覆写的直接采用，其余继承默认值并避让已被覆写占用的键位。
        for meta in SHORTCUT_CATALOG {
            if let Some(keys) = explicit_cmds.remove(&meta.id) {
                bindings.insert(meta.id, keys);
                continue;
            }
            let mut defaults: Vec<String> = Vec::new();
            for &raw_default in meta.default_keys {
                if defaults.len() >= MAX_KEYS_PER_COMMAND {
                    break;
                }
                let Ok(canonical) = normalize_shortcut_str(raw_default) else {
                    continue;
                };
                if defaults.contains(&canonical) || used_keys.contains_key(&canonical) {
                    continue;
                }
                used_keys.insert(canonical.clone(), meta.id);
                defaults.push(canonical);
            }
            bindings.insert(meta.id, defaults);
        }

        Self { bindings }
    }

    /// 返回某命令当前生效的规范键位串列表（0..=3 项）。
    pub fn keys_for(&self, id: ShortcutCommandId) -> &[String] {
        self.bindings.get(&id).map_or(&[], Vec::as_slice)
    }

    /// 返回某命令用于菜单、命令面板和 Tooltip 的主快捷键展示文案；无快捷键时返回 `None`。
    pub fn primary_display(&self, id: ShortcutCommandId) -> Option<String> {
        self.keys_for(id)
            .first()
            .map(|k| format_shortcut_display(k))
    }

    /// 判断某命令当前键位是否与默认键位存在差异。
    pub fn is_customized(&self, id: ShortcutCommandId) -> bool {
        let current = self.keys_for(id);
        let defaults = id.meta().default_keys;
        if current.len() != defaults.len() {
            return true;
        }
        current
            .iter()
            .zip(defaults.iter())
            .any(|(cur, def)| cur.as_str() != *def)
    }

    /// 统计当前存在自定义改动的命令数量。
    pub fn customized_count(&self) -> usize {
        SHORTCUT_CATALOG
            .iter()
            .filter(|meta| self.is_customized(meta.id))
            .count()
    }

    /// 是否存在任何自定义改动（用于控制「恢复全部默认快捷键」按钮状态）。
    pub fn has_any_customization(&self) -> bool {
        SHORTCUT_CATALOG
            .iter()
            .any(|meta| self.is_customized(meta.id))
    }

    /// 精确查找某规范键位当前归属的命令（跨全局与编辑器作用域统一判冲突）。
    pub fn find_owner(&self, canonical_key: &str) -> Option<ShortcutCommandId> {
        SHORTCUT_CATALOG.iter().find_map(|meta| {
            self.keys_for(meta.id)
                .iter()
                .any(|k| k == canonical_key)
                .then_some(meta.id)
        })
    }

    /// 导出差异化持久化配置（仅记录与默认值不同的条目；无快捷键导出为空数组 `[]`）。
    pub fn to_settings(&self) -> ShortcutSettings {
        let mut overrides = BTreeMap::new();
        for meta in SHORTCUT_CATALOG {
            if self.is_customized(meta.id) {
                overrides.insert(meta.id.as_str().to_owned(), self.keys_for(meta.id).to_vec());
            }
        }
        ShortcutSettings { overrides }
    }

    /// 预览为目标命令设置新键位时的冲突占用命令（不修改状态；排除目标命令自身指定槽位）。
    pub fn preview_conflict(
        &self,
        target: ShortcutCommandId,
        slot: Option<usize>,
        canonical_key: &str,
    ) -> Result<Option<ShortcutCommandId>, ShortcutValidationError> {
        let current = self.keys_for(target);
        if let Some(idx) = slot {
            if current.get(idx).map(String::as_str) == Some(canonical_key) {
                return Ok(None);
            }
            if current
                .iter()
                .enumerate()
                .any(|(i, k)| i != idx && k == canonical_key)
            {
                return Err(ShortcutValidationError::DuplicateInSameCommand);
            }
        } else {
            if current.len() >= MAX_KEYS_PER_COMMAND {
                return Err(ShortcutValidationError::MaxKeysReached);
            }
            if current.iter().any(|k| k == canonical_key) {
                return Err(ShortcutValidationError::DuplicateInSameCommand);
            }
        }

        let owner = self.find_owner(canonical_key).filter(|&id| id != target);
        Ok(owner)
    }

    /// 预览在指定草稿键位列表下追加新键位时的冲突占用命令（不修改状态）。
    pub fn preview_candidate_for_draft(
        &self,
        target: ShortcutCommandId,
        draft_keys: &[String],
        canonical_key: &str,
    ) -> Result<Option<ShortcutCommandId>, ShortcutValidationError> {
        if draft_keys.len() >= MAX_KEYS_PER_COMMAND {
            return Err(ShortcutValidationError::MaxKeysReached);
        }
        if draft_keys.iter().any(|k| k == canonical_key) {
            return Err(ShortcutValidationError::DuplicateInSameCommand);
        }
        let owner = self.find_owner(canonical_key).filter(|&id| id != target);
        Ok(owner)
    }

    /// 一次性将目标命令的绑定替换为指定键位列表（允许空列表表示“无快捷键”）；
    /// 若新键被其他命令占用则自动从原命令迁出，返回 `(规范键位, 原占用命令)` 列表。
    pub fn replace_keys(
        &mut self,
        target: ShortcutCommandId,
        raw_keys: &[String],
    ) -> Result<Vec<(String, ShortcutCommandId)>, ShortcutValidationError> {
        if raw_keys.len() > MAX_KEYS_PER_COMMAND {
            return Err(ShortcutValidationError::MaxKeysReached);
        }
        let mut cleaned: Vec<String> = Vec::with_capacity(raw_keys.len());
        for raw in raw_keys {
            let canonical = normalize_shortcut_str(raw)?;
            if cleaned.contains(&canonical) {
                return Err(ShortcutValidationError::DuplicateInSameCommand);
            }
            cleaned.push(canonical);
        }

        let mut migrated = Vec::new();
        for key in &cleaned {
            if let Some(owner) = self.find_owner(key).filter(|&id| id != target) {
                if let Some(owner_keys) = self.bindings.get_mut(&owner) {
                    owner_keys.retain(|k| k != key);
                }
                migrated.push((key.clone(), owner));
            }
        }

        self.bindings.insert(target, cleaned);
        Ok(migrated)
    }

    /// 设置或替换目标命令的快捷键；若新键被其他命令占用则自动从原命令迁出并返回被迁移的命令列表。
    pub fn set_key(
        &mut self,
        target: ShortcutCommandId,
        slot: Option<usize>,
        raw_or_canonical: &str,
    ) -> Result<Vec<ShortcutCommandId>, ShortcutValidationError> {
        let canonical = normalize_shortcut_str(raw_or_canonical)?;
        let conflict = self.preview_conflict(target, slot, &canonical)?;

        let mut migrated = Vec::new();
        if let Some(owner) = conflict {
            if let Some(owner_keys) = self.bindings.get_mut(&owner) {
                owner_keys.retain(|k| k != &canonical);
            }
            migrated.push(owner);
        }

        let target_keys = self.bindings.entry(target).or_default();
        if let Some(idx) = slot {
            if idx < target_keys.len() {
                target_keys[idx] = canonical;
            } else if target_keys.len() < MAX_KEYS_PER_COMMAND {
                target_keys.push(canonical);
            }
        } else {
            target_keys.push(canonical);
        }

        Ok(migrated)
    }

    /// 移除目标命令指定槽位的快捷键（移除全部后即进入“未设置 / 无快捷键”状态）。
    pub fn remove_key(&mut self, target: ShortcutCommandId, slot: usize) -> bool {
        let Some(keys) = self.bindings.get_mut(&target) else {
            return false;
        };
        if slot >= keys.len() {
            return false;
        }
        keys.remove(slot);
        true
    }

    /// 将单条命令恢复为默认绑定；若默认键正被其他命令占用则自动迁回并返回受影响命令列表。
    pub fn reset_command(&mut self, target: ShortcutCommandId) -> Vec<ShortcutCommandId> {
        let defaults: Vec<String> = target
            .meta()
            .default_keys
            .iter()
            .map(|&k| k.to_owned())
            .collect();

        let mut migrated = Vec::new();
        for key in &defaults {
            for meta in SHORTCUT_CATALOG {
                if meta.id == target {
                    continue;
                }
                if let Some(owner_keys) = self.bindings.get_mut(&meta.id) {
                    let before = owner_keys.len();
                    owner_keys.retain(|k| k != key);
                    if owner_keys.len() != before && !migrated.contains(&meta.id) {
                        migrated.push(meta.id);
                    }
                }
            }
        }

        self.bindings.insert(target, defaults);
        migrated
    }

    /// 将全部命令重置为默认快捷键。
    pub fn reset_all(&mut self) {
        *self = Self::default();
    }

    /// 按文本关键词搜索命令（空白分词多词 AND，匹配标题、英文别名、分组名、当前生效及默认键位文本）。
    pub fn search_commands(&self, query: &str) -> Vec<ShortcutCommandId> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|part| part.to_lowercase())
            .filter(|part| !part.is_empty())
            .collect();
        if tokens.is_empty() {
            return SHORTCUT_CATALOG.iter().map(|m| m.id).collect();
        }

        SHORTCUT_CATALOG
            .iter()
            .filter(|meta| self.matches_all_tokens(meta, &tokens))
            .map(|meta| meta.id)
            .collect()
    }

    /// 按规范键位反查占用该快捷键的命令列表。
    pub fn commands_using_key(&self, canonical_key: &str) -> Vec<ShortcutCommandId> {
        SHORTCUT_CATALOG
            .iter()
            .filter(|meta| {
                self.keys_for(meta.id)
                    .iter()
                    .any(|k| k == canonical_key)
            })
            .map(|meta| meta.id)
            .collect()
    }

    fn matches_all_tokens(&self, meta: &ShortcutCommandMeta, tokens: &[String]) -> bool {
        let title_lower = meta.title.to_lowercase();
        let group_lower = meta.group.label().to_lowercase();
        let id_lower = meta.id.as_str().to_lowercase();

        let active_keys: Vec<(String, String)> = self
            .keys_for(meta.id)
            .iter()
            .map(|k| (k.to_lowercase(), format_shortcut_display(k).to_lowercase()))
            .collect();
        let default_keys: Vec<(String, String)> = meta
            .default_keys
            .iter()
            .map(|k| (k.to_lowercase(), format_shortcut_display(k).to_lowercase()))
            .collect();

        tokens.iter().all(|token| {
            title_lower.contains(token)
                || group_lower.contains(token)
                || id_lower.contains(token)
                || meta
                    .keywords
                    .iter()
                    .any(|kw| kw.to_lowercase().contains(token))
                || active_keys
                    .iter()
                    .any(|(canon, disp)| canon.contains(token) || disp.contains(token))
                || default_keys
                    .iter()
                    .any(|(canon, disp)| canon.contains(token) || disp.contains(token))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn catalog_integrity_and_unique_defaults() {
        assert_eq!(SHORTCUT_CATALOG.len(), 62);
        let mut seen_ids = HashSet::new();
        let mut seen_str_ids = HashSet::new();
        let mut seen_default_keys = HashSet::new();

        for meta in SHORTCUT_CATALOG {
            assert!(seen_ids.insert(meta.id), "重复命令 {:?}", meta.id);
            assert!(
                seen_str_ids.insert(meta.id.as_str()),
                "重复命令 ID {}",
                meta.id.as_str()
            );
            assert_eq!(ShortcutCommandId::from_id(meta.id.as_str()), Some(meta.id));
            assert!(!meta.title.is_empty());
            for &def in meta.default_keys {
                let normalized = normalize_shortcut_str(def)
                    .unwrap_or_else(|e| panic!("默认键 {def} 非法: {e}"));
                assert_eq!(
                    normalized, def,
                    "默认键 {} 必须已是规范串（实际规范为 {}）",
                    def, normalized
                );
                assert!(
                    seen_default_keys.insert(normalized),
                    "默认快捷键 {def} 存在重复绑定"
                );
            }
        }
    }

    #[test]
    fn typora_defaults_keep_unassigned_commands_customizable() {
        let mut resolved = ResolvedShortcuts::default();
        for id in [
            ShortcutCommandId::FileOpenFolder,
            ShortcutCommandId::ViewSearchFiles,
            ShortcutCommandId::ViewPalette,
            ShortcutCommandId::EditCopyPlain,
            ShortcutCommandId::FormatIndent,
            ShortcutCommandId::FormatOutdent,
        ] {
            assert!(resolved.keys_for(id).is_empty(), "{id:?}");
            assert_eq!(resolved.primary_display(id), None, "{id:?}");
        }
        assert_eq!(
            resolved.find_owner("ctrl-shift-0"),
            Some(ShortcutCommandId::ViewZoomReset)
        );
        assert_eq!(
            resolved.find_owner("ctrl-0"),
            Some(ShortcutCommandId::FormatParagraph)
        );
        for key in ["ctrl-y", "ctrl-shift-z"] {
            assert_eq!(resolved.find_owner(key), Some(ShortcutCommandId::EditRedo));
        }

        // 旧版命令面板键若由用户显式绑定，升级后仍会生效。
        let palette = ShortcutCommandId::ViewPalette;
        resolved.set_key(palette, None, "ctrl-shift-p").unwrap();
        let mut reloaded = ResolvedShortcuts::from_settings(&resolved.to_settings());
        assert_eq!(reloaded.find_owner("ctrl-shift-p"), Some(palette));
        reloaded.reset_command(palette);
        assert!(reloaded.keys_for(palette).is_empty());
        assert!(reloaded.to_settings().overrides.is_empty());
    }

    #[test]
    fn windows_shifted_punctuation_and_modifiers_normalize_identically() {
        // 模拟 GPUI Windows get_shifted_key 消去 shift 并将键名变为上档符号的行为。
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, "+"),
            Ok("ctrl-shift-=".into())
        );
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, "~"),
            Ok("ctrl-shift-`".into())
        );
        assert_eq!(
            normalize_keystroke(false, true, false, false, false, "%"),
            Ok("alt-shift-5".into())
        );
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, "{"),
            Ok("ctrl-shift-[".into())
        );
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, "}"),
            Ok("ctrl-shift-]".into())
        );
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, "_"),
            Ok("ctrl-shift--".into())
        );
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, "("),
            Ok("ctrl-shift-9".into())
        );
        assert_eq!(
            normalize_keystroke(true, false, false, false, false, ")"),
            Ok("ctrl-shift-0".into())
        );

        // 文本形式兼容 `-` 与 `+`、大小写与修饰键乱序。
        assert_eq!(normalize_shortcut_str("Shift+Ctrl+Z"), Ok("ctrl-shift-z".into()));
        assert_eq!(normalize_shortcut_str("Alt+Ctrl+K"), Ok("ctrl-alt-k".into()));
        assert_eq!(normalize_shortcut_str("Ctrl+-"), Ok("ctrl--".into()));
        assert_eq!(normalize_shortcut_str("Ctrl+Shift+-"), Ok("ctrl-shift--".into()));
        assert_eq!(normalize_shortcut_str("Ctrl++"), Ok("ctrl-shift-=".into()));
        assert_eq!(normalize_shortcut_str("F5"), Ok("f5".into()));
        assert_eq!(normalize_shortcut_str("Shift+F3"), Ok("shift-f3".into()));
    }

    #[test]
    fn validation_rejects_reserved_and_typing_keys() {
        assert_eq!(
            normalize_shortcut_str(""),
            Err(ShortcutValidationError::Empty)
        );
        assert_eq!(
            normalize_shortcut_str("ctrl"),
            Err(ShortcutValidationError::ModifierOnly)
        );
        assert_eq!(
            normalize_keystroke(false, false, false, false, false, "control"),
            Err(ShortcutValidationError::ModifierOnly)
        );
        assert_eq!(
            normalize_shortcut_str("win-s"),
            Err(ShortcutValidationError::UnsupportedModifier)
        );
        assert_eq!(
            normalize_shortcut_str("fn-f1"),
            Err(ShortcutValidationError::UnsupportedModifier)
        );
        assert_eq!(
            normalize_shortcut_str("escape"),
            Err(ShortcutValidationError::ReservedEscape)
        );
        assert_eq!(
            normalize_shortcut_str("ctrl-escape"),
            Err(ShortcutValidationError::ReservedEscape)
        );
        assert_eq!(
            normalize_shortcut_str("alt-f4"),
            Err(ShortcutValidationError::ReservedAltF4)
        );
        assert_eq!(
            normalize_shortcut_str("ctrl-home"),
            Err(ShortcutValidationError::ReservedEditorNav)
        );
        assert_eq!(
            normalize_shortcut_str("ctrl-end"),
            Err(ShortcutValidationError::ReservedEditorNav)
        );
        assert_eq!(
            normalize_shortcut_str("a"),
            Err(ShortcutValidationError::RequiresModifierForTypingKey)
        );
        assert_eq!(
            normalize_shortcut_str("shift-a"),
            Err(ShortcutValidationError::RequiresModifierForTypingKey)
        );
        assert_eq!(
            normalize_shortcut_str("enter"),
            Err(ShortcutValidationError::RequiresModifierForNavKey)
        );
        assert_eq!(
            normalize_shortcut_str("shift-enter"),
            Err(ShortcutValidationError::RequiresModifierForNavKey)
        );
        assert_eq!(
            normalize_shortcut_str("space"),
            Err(ShortcutValidationError::RequiresModifierForNavKey)
        );
        assert_eq!(
            normalize_shortcut_str("ctrl-中文"),
            Err(ShortcutValidationError::UnsupportedKey)
        );

        // 允许 Ctrl+Shift+Home / Ctrl+Enter / Ctrl+Shift+Backspace / F2。
        assert_eq!(
            normalize_shortcut_str("ctrl-shift-home"),
            Ok("ctrl-shift-home".into())
        );
        assert_eq!(
            normalize_shortcut_str("ctrl-enter"),
            Ok("ctrl-enter".into())
        );
        assert_eq!(
            normalize_shortcut_str("ctrl-shift-backspace"),
            Ok("ctrl-shift-backspace".into())
        );
        assert_eq!(normalize_shortcut_str("f2"), Ok("f2".into()));
    }

    #[test]
    fn display_formatting_matches_windows_conventions() {
        assert_eq!(format_shortcut_display("ctrl-b"), "Ctrl+B");
        assert_eq!(format_shortcut_display("ctrl-shift-="), "Ctrl+Shift+=");
        assert_eq!(format_shortcut_display("ctrl-shift--"), "Ctrl+Shift+-");
        assert_eq!(format_shortcut_display("ctrl--"), "Ctrl+-");
        assert_eq!(format_shortcut_display("ctrl-,"), "Ctrl+,");
        assert_eq!(format_shortcut_display("ctrl-\\"), "Ctrl+\\");
        assert_eq!(format_shortcut_display("ctrl-shift-`"), "Ctrl+Shift+`");
        assert_eq!(format_shortcut_display("alt-shift-5"), "Alt+Shift+5");
        assert_eq!(format_shortcut_display("ctrl-enter"), "Ctrl+Enter");
        assert_eq!(
            format_shortcut_display("ctrl-shift-backspace"),
            "Ctrl+Shift+Backspace"
        );
        assert_eq!(format_shortcut_display("f6"), "F6");
        assert_eq!(format_shortcut_display("ctrl-up"), "Ctrl+↑");
    }

    #[test]
    fn unbinding_to_empty_persists_distinct_from_default() {
        let mut resolved = ResolvedShortcuts::default();
        assert!(resolved.remove_key(ShortcutCommandId::FormatBold, 0));
        assert!(resolved.keys_for(ShortcutCommandId::FormatBold).is_empty());
        assert_eq!(resolved.primary_display(ShortcutCommandId::FormatBold), None);
        assert!(resolved.is_customized(ShortcutCommandId::FormatBold));

        let exported = resolved.to_settings();
        assert_eq!(
            exported.overrides.get("format.bold"),
            Some(&Vec::<String>::new())
        );

        let reloaded = ResolvedShortcuts::from_settings(&exported);
        assert!(reloaded.keys_for(ShortcutCommandId::FormatBold).is_empty());
        assert!(reloaded.is_customized(ShortcutCommandId::FormatBold));
    }

    #[test]
    fn cross_scope_conflict_migration_and_single_reset() {
        let mut resolved = ResolvedShortcuts::default();
        // 把全局「保存 (ctrl-s)」迁给编辑器「粗体」。
        let migrated = resolved
            .set_key(ShortcutCommandId::FormatBold, Some(0), "ctrl-s")
            .unwrap();
        assert_eq!(migrated, vec![ShortcutCommandId::FileSave]);
        assert_eq!(
            resolved.keys_for(ShortcutCommandId::FormatBold),
            &["ctrl-s".to_owned()]
        );
        // 原「保存」唯一键被迁走，自动变为无快捷键。
        assert!(resolved.keys_for(ShortcutCommandId::FileSave).is_empty());
        assert_eq!(resolved.customized_count(), 2);

        // 单个重置「保存」时，自动从「粗体」迁回 ctrl-s。
        let back = resolved.reset_command(ShortcutCommandId::FileSave);
        assert_eq!(back, vec![ShortcutCommandId::FormatBold]);
        assert_eq!(
            resolved.keys_for(ShortcutCommandId::FileSave),
            &["ctrl-s".to_owned()]
        );
        assert!(resolved.keys_for(ShortcutCommandId::FormatBold).is_empty());
        assert!(!resolved.is_customized(ShortcutCommandId::FileSave));
        assert!(resolved.is_customized(ShortcutCommandId::FormatBold));

        // 全部重置清空所有差异。
        resolved.reset_all();
        assert!(!resolved.has_any_customization());
        assert!(resolved.to_settings().overrides.is_empty());
    }

    #[test]
    fn loading_sanitizes_corrupt_and_conflicting_overrides() {
        let mut overrides = BTreeMap::new();
        overrides.insert("unknown.cmd".into(), vec!["ctrl-b".into()]);
        // 显式把 ctrl-s 赋给粗体，同时混入非法键、重复键与超上限键。
        overrides.insert(
            "format.bold".into(),
            vec![
                "Ctrl+S".into(),
                "alt-f4".into(),
                "ctrl-s".into(),
                "f5".into(),
                "f6".into(),
                "f7".into(),
            ],
        );
        let settings = ShortcutSettings { overrides };
        let resolved = ResolvedShortcuts::from_settings(&settings);

        assert_eq!(
            resolved.keys_for(ShortcutCommandId::FormatBold),
            &["ctrl-s".to_owned(), "f5".to_owned(), "f6".to_owned()]
        );
        // 未覆写的 file.save 自动让出 ctrl-s。
        assert!(resolved.keys_for(ShortcutCommandId::FileSave).is_empty());
    }

    #[test]
    fn replace_keys_supports_batch_edit_unbinding_and_migration() {
        let mut resolved = ResolvedShortcuts::default();
        // 保留原键并追加来自「保存」的 ctrl-s。
        let migrated = resolved
            .replace_keys(
                ShortcutCommandId::FormatBold,
                &["ctrl-b".into(), "ctrl-s".into()],
            )
            .unwrap();
        assert_eq!(migrated, vec![("ctrl-s".into(), ShortcutCommandId::FileSave)]);
        assert_eq!(
            resolved.keys_for(ShortcutCommandId::FormatBold),
            &["ctrl-b".to_owned(), "ctrl-s".to_owned()]
        );
        assert!(resolved.keys_for(ShortcutCommandId::FileSave).is_empty());

        // 传空列表设为无快捷键。
        let empty_migrated = resolved
            .replace_keys(ShortcutCommandId::FormatBold, &[])
            .unwrap();
        assert!(empty_migrated.is_empty());
        assert!(resolved.keys_for(ShortcutCommandId::FormatBold).is_empty());
        assert!(resolved.is_customized(ShortcutCommandId::FormatBold));

        // 拒绝同命令重复或超上限。
        assert_eq!(
            resolved.replace_keys(
                ShortcutCommandId::FormatBold,
                &["f5".into(), "f5".into()]
            ),
            Err(ShortcutValidationError::DuplicateInSameCommand)
        );
        assert_eq!(
            resolved.replace_keys(
                ShortcutCommandId::FormatBold,
                &["f5".into(), "f6".into(), "f7".into(), "f8".into()]
            ),
            Err(ShortcutValidationError::MaxKeysReached)
        );
    }

    #[test]
    fn search_matches_chinese_english_and_key_text() {
        let resolved = ResolvedShortcuts::default();
        let by_key = resolved.search_commands("Ctrl+Shift+K");
        assert_eq!(by_key, vec![ShortcutCommandId::InsertCodeFence]);

        let by_cn = resolved.search_commands("粗体");
        assert_eq!(by_cn, vec![ShortcutCommandId::FormatBold]);

        let by_multi = resolved.search_commands("标题 3");
        assert_eq!(by_multi, vec![ShortcutCommandId::FormatHeading3]);

        let by_exact = resolved.commands_using_key("ctrl-shift-z");
        assert_eq!(by_exact, vec![ShortcutCommandId::EditRedo]);
    }
}
