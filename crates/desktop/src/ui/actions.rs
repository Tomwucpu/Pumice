//! 编辑器、表格与弹出控件共用的 GPUI Action 声明。

use gpui::actions;

// 导航与选区基础动作由 `ui::field` 定义并在此统一重导出，避免同命名空间重复注册。
pub use crate::ui::field::{
    Backspace, Copy, Cut, Delete, End, Home, Left, Paste, Right, SelectAll, SelectLeft,
    SelectRight,
};

actions!(
    editor,
    [
        Up,
        Down,
        SelectUp,
        SelectDown,
        SelectHome,
        SelectEnd,
        Start,
        Finish,
        Enter,
        SoftBreak,
        ExitCodeBlock,
        Tab,
        BackTab,
        Bold,
        Italic,
        Underline,
        InlineCode,
        Strike,
        InsertLink,
        ClearFormat,
        Paragraph,
        PromoteHeading,
        DemoteHeading,
        Quote,
        OrderedList,
        UnorderedList,
        InsertTable,
        Heading1,
        Heading2,
        Heading3,
        Heading4,
        Heading5,
        Heading6,
        CopyPlain,
        InsertCodeFence,
        Undo,
        Redo,
        ToggleSource,
        ToggleSidebar,
        Find,
        SearchFiles,
        OpenFolder,
        Palette,
        InsertPicture,
        Save,
        SaveAs,
        Open,
        New,
        Dismiss,
    ]
);
