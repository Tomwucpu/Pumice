//! 全局、编辑器、单行输入框与灯箱作用域快捷键注册表（支持运行期热更新）。

use gpui::{App, KeyBinding, KeybindingKeystroke, Keystroke};
use pumice_storage::{
    ResolvedShortcuts, SHORTCUT_CATALOG, ShortcutCommandId, ShortcutScope, ShortcutSettings,
};

use crate::ui::{ActiveShortcuts, actions::*};

/// 启动时按默认配置注册快捷键（兼容入口）。
#[allow(dead_code)]
pub fn register(cx: &mut App) {
    apply(&ShortcutSettings::default(), cx);
}

/// 根据最新快捷键配置原子重建全局 `Keymap` 并更新 `ActiveShortcuts` 全局状态。
pub fn apply(shortcuts: &ShortcutSettings, cx: &mut App) {
    let resolved = ResolvedShortcuts::from_settings(shortcuts);
    cx.set_global(ActiveShortcuts(resolved.clone()));

    cx.clear_key_bindings();

    let mut bindings = Vec::with_capacity(110);
    push_builtin_bindings(&mut bindings);
    let mapper = cx.keyboard_mapper();
    push_customizable_bindings(
        &resolved,
        |stroke| KeybindingKeystroke::new_with_mapper(stroke, true, mapper.as_ref()),
        &mut bindings,
    );
    cx.bind_keys(bindings);
}

/// 内置固定键：单行输入框独立上下文 `Field`、正文基础导航输入键、翻页、`Alt+F4`、`Esc` 与灯箱局部键。
fn push_builtin_bindings(out: &mut Vec<KeyBinding>) {
    out.extend([
        // ── 单行输入框（独立于 Editor，避免用户改键或解绑剪贴板后锁死搜索框与设置输入）──
        KeyBinding::new("left", Left, Some("Field")),
        KeyBinding::new("right", Right, Some("Field")),
        KeyBinding::new("shift-left", SelectLeft, Some("Field")),
        KeyBinding::new("shift-right", SelectRight, Some("Field")),
        KeyBinding::new("home", Home, Some("Field")),
        KeyBinding::new("end", End, Some("Field")),
        KeyBinding::new("backspace", Backspace, Some("Field")),
        KeyBinding::new("delete", Delete, Some("Field")),
        KeyBinding::new("ctrl-a", SelectAll, Some("Field")),
        KeyBinding::new("ctrl-c", Copy, Some("Field")),
        KeyBinding::new("ctrl-x", Cut, Some("Field")),
        KeyBinding::new("ctrl-v", Paste, Some("Field")),
        // ── 正文编辑器基础导航与输入固定键 ──
        KeyBinding::new("left", Left, Some("Editor")),
        KeyBinding::new("right", Right, Some("Editor")),
        KeyBinding::new("up", Up, Some("Editor")),
        KeyBinding::new("down", Down, Some("Editor")),
        KeyBinding::new("shift-left", SelectLeft, Some("Editor")),
        KeyBinding::new("shift-right", SelectRight, Some("Editor")),
        KeyBinding::new("shift-up", SelectUp, Some("Editor")),
        KeyBinding::new("shift-down", SelectDown, Some("Editor")),
        KeyBinding::new("home", Home, Some("Editor")),
        KeyBinding::new("end", End, Some("Editor")),
        KeyBinding::new("shift-home", SelectHome, Some("Editor")),
        KeyBinding::new("shift-end", SelectEnd, Some("Editor")),
        KeyBinding::new("ctrl-home", Start, Some("Editor")),
        KeyBinding::new("ctrl-end", Finish, Some("Editor")),
        KeyBinding::new("backspace", Backspace, Some("Editor")),
        KeyBinding::new("delete", Delete, Some("Editor")),
        KeyBinding::new("ctrl-backspace", DeleteWordBackward, Some("Editor")),
        KeyBinding::new("ctrl-delete", DeleteWordForward, Some("Editor")),
        KeyBinding::new("enter", Enter, Some("Editor")),
        KeyBinding::new("shift-enter", SoftBreak, Some("Editor")),
        KeyBinding::new("tab", Tab, Some("Editor")),
        KeyBinding::new("shift-tab", BackTab, Some("Editor")),
        KeyBinding::new("alt-up", TableMoveRowUp, Some("Editor")),
        KeyBinding::new("alt-down", TableMoveRowDown, Some("Editor")),
        KeyBinding::new("alt-left", TableMoveColLeft, Some("Editor")),
        KeyBinding::new("alt-right", TableMoveColRight, Some("Editor")),
        // ── 全局固定键 ──
        KeyBinding::new("pageup", PageUp, None),
        KeyBinding::new("pagedown", PageDown, None),
        KeyBinding::new("alt-f4", CloseWindow, None),
        KeyBinding::new("escape", Dismiss, None),
        // ── 灯箱局部固定键 ──
        KeyBinding::new("escape", LightboxClose, Some("Lightbox")),
        KeyBinding::new("=", LightboxZoomIn, Some("Lightbox")),
        KeyBinding::new("shift-=", LightboxZoomIn, Some("Lightbox")),
        KeyBinding::new("+", LightboxZoomIn, Some("Lightbox")),
        KeyBinding::new("-", LightboxZoomOut, Some("Lightbox")),
        KeyBinding::new("0", LightboxFit, Some("Lightbox")),
    ]);
}

/// 将当前生效的可自定义键位注册到 GPUI `Keymap`。
fn push_customizable_bindings(
    resolved: &ResolvedShortcuts,
    map_keystroke: impl Fn(Keystroke) -> KeybindingKeystroke,
    out: &mut Vec<KeyBinding>,
) {
    for meta in SHORTCUT_CATALOG {
        let context = match meta.scope {
            ShortcutScope::Global => None,
            ShortcutScope::Editor => Some("Editor"),
        };
        for key in resolved.keys_for(meta.id) {
            // Windows 的按键事件将 Shift+数字或标点转换为上档符号，例如 Shift+0 → `)`。
            let stroke = Keystroke::parse(key).expect("已校验的快捷键应符合 GPUI 格式");
            let mapped = map_keystroke(stroke);
            out.push(binding_for_command(
                meta.id,
                &mapped.inner().unparse(),
                context,
            ));
        }
    }
}

fn binding_for_command(
    id: ShortcutCommandId,
    key: &str,
    context: Option<&'static str>,
) -> KeyBinding {
    match id {
        // 文件与窗口
        ShortcutCommandId::FileNew => KeyBinding::new(key, New, context),
        ShortcutCommandId::FileNewWindow => KeyBinding::new(key, NewWindow, context),
        ShortcutCommandId::FileOpen => KeyBinding::new(key, Open, context),
        ShortcutCommandId::FileOpenFolder => KeyBinding::new(key, OpenFolder, context),
        ShortcutCommandId::FileQuickOpen => KeyBinding::new(key, QuickOpen, context),
        ShortcutCommandId::FileSave => KeyBinding::new(key, Save, context),
        ShortcutCommandId::FileSaveAs => KeyBinding::new(key, SaveAs, context),
        ShortcutCommandId::FileToggleMenu => KeyBinding::new(key, ToggleFileMenu, context),
        ShortcutCommandId::AppOpenSettings => KeyBinding::new(key, OpenSettings, context),
        ShortcutCommandId::WindowClose => KeyBinding::new(key, CloseWindow, context),
        // 视图与查找
        ShortcutCommandId::ViewToggleMenu => KeyBinding::new(key, ToggleViewMenu, context),
        ShortcutCommandId::ViewToggleSource => KeyBinding::new(key, ToggleSource, context),
        ShortcutCommandId::ViewToggleSidebar => KeyBinding::new(key, ToggleSidebar, context),
        ShortcutCommandId::ViewOutline => KeyBinding::new(key, ShowOutline, context),
        ShortcutCommandId::ViewFileList => KeyBinding::new(key, ShowFileList, context),
        ShortcutCommandId::ViewFileTree => KeyBinding::new(key, ShowFileTree, context),
        ShortcutCommandId::ViewFind => KeyBinding::new(key, Find, context),
        ShortcutCommandId::ViewReplace => KeyBinding::new(key, Replace, context),
        ShortcutCommandId::ViewSearchFiles => KeyBinding::new(key, SearchFiles, context),
        ShortcutCommandId::ViewPalette => KeyBinding::new(key, Palette, context),
        ShortcutCommandId::ViewZoomIn => KeyBinding::new(key, ZoomIn, context),
        ShortcutCommandId::ViewZoomOut => KeyBinding::new(key, ZoomOut, context),
        ShortcutCommandId::ViewZoomReset => KeyBinding::new(key, ZoomReset, context),
        ShortcutCommandId::ViewToggleStatusBar => KeyBinding::new(key, ToggleStatusBar, context),
        ShortcutCommandId::ViewToggleToolbar => KeyBinding::new(key, ToggleToolbar, context),
        ShortcutCommandId::ViewToggleFocusMode => KeyBinding::new(key, ToggleFocusMode, context),
        ShortcutCommandId::ViewToggleTypewriterMode => {
            KeyBinding::new(key, ToggleTypewriterMode, context)
        }
        ShortcutCommandId::ViewTogglePreviewMode => {
            KeyBinding::new(key, TogglePreviewMode, context)
        }
        // 编辑与剪贴板
        ShortcutCommandId::EditUndo => KeyBinding::new(key, Undo, context),
        ShortcutCommandId::EditRedo => KeyBinding::new(key, Redo, context),
        ShortcutCommandId::EditCopy => KeyBinding::new(key, Copy, context),
        ShortcutCommandId::EditCopyPlain => KeyBinding::new(key, CopyPlain, context),
        ShortcutCommandId::EditCut => KeyBinding::new(key, Cut, context),
        ShortcutCommandId::EditPaste => KeyBinding::new(key, Paste, context),
        ShortcutCommandId::EditSelectAll => KeyBinding::new(key, SelectAll, context),
        // 标题与段落
        ShortcutCommandId::FormatParagraph => KeyBinding::new(key, Paragraph, context),
        ShortcutCommandId::FormatHeading1 => KeyBinding::new(key, Heading1, context),
        ShortcutCommandId::FormatHeading2 => KeyBinding::new(key, Heading2, context),
        ShortcutCommandId::FormatHeading3 => KeyBinding::new(key, Heading3, context),
        ShortcutCommandId::FormatHeading4 => KeyBinding::new(key, Heading4, context),
        ShortcutCommandId::FormatHeading5 => KeyBinding::new(key, Heading5, context),
        ShortcutCommandId::FormatHeading6 => KeyBinding::new(key, Heading6, context),
        ShortcutCommandId::FormatPromoteHeading => KeyBinding::new(key, PromoteHeading, context),
        ShortcutCommandId::FormatDemoteHeading => KeyBinding::new(key, DemoteHeading, context),
        // 行内格式
        ShortcutCommandId::FormatBold => KeyBinding::new(key, Bold, context),
        ShortcutCommandId::FormatItalic => KeyBinding::new(key, Italic, context),
        ShortcutCommandId::FormatUnderline => KeyBinding::new(key, Underline, context),
        ShortcutCommandId::FormatInlineCode => KeyBinding::new(key, InlineCode, context),
        ShortcutCommandId::FormatStrike => KeyBinding::new(key, Strike, context),
        ShortcutCommandId::FormatInsertLink => KeyBinding::new(key, InsertLink, context),
        ShortcutCommandId::FormatClearFormat => KeyBinding::new(key, ClearFormat, context),
        // 插入与块级
        ShortcutCommandId::InsertPicture => KeyBinding::new(key, InsertPicture, context),
        ShortcutCommandId::InsertTable => KeyBinding::new(key, InsertTable, context),
        ShortcutCommandId::InsertCodeFence => KeyBinding::new(key, InsertCodeFence, context),
        ShortcutCommandId::InsertMathBlock => KeyBinding::new(key, InsertMathBlock, context),
        ShortcutCommandId::FormatQuote => KeyBinding::new(key, Quote, context),
        ShortcutCommandId::FormatOrderedList => KeyBinding::new(key, OrderedList, context),
        ShortcutCommandId::FormatUnorderedList => KeyBinding::new(key, UnorderedList, context),
        ShortcutCommandId::FormatIndent => KeyBinding::new(key, Indent, context),
        ShortcutCommandId::FormatOutdent => KeyBinding::new(key, Outdent, context),
        ShortcutCommandId::EditExitCodeBlock => KeyBinding::new(key, ExitCodeBlock, context),
        ShortcutCommandId::TableDeleteRow => KeyBinding::new(key, TableDeleteRow, context),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_reset_matches_the_shifted_windows_key_event() {
        let mut bindings = Vec::new();
        push_customizable_bindings(
            &ResolvedShortcuts::default(),
            |mut stroke| {
                // 模拟 Windows 美式键盘布局发送 Shift+0 的方式。
                if stroke.key == "0" && stroke.modifiers.shift {
                    stroke.key = ")".into();
                    stroke.modifiers.shift = false;
                }
                KeybindingKeystroke::from_keystroke(stroke)
            },
            &mut bindings,
        );
        for (event, action) in [
            ("ctrl-)", &ZoomReset as &dyn gpui::Action),
            ("ctrl-0", &Paragraph as &dyn gpui::Action),
        ] {
            let event = Keystroke::parse(event).unwrap();
            let mut matching = bindings.iter().filter(|binding| {
                binding.match_keystrokes(std::slice::from_ref(&event)) == Some(false)
            });
            assert!(matching.next().unwrap().action().partial_eq(action));
            assert!(matching.next().is_none());
        }
    }
}
