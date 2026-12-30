//! 分层语义颜色令牌，覆盖表面、文字、边框、强调色、状态、语法高亮、Markdown 与浮层。

use gpui::Rgba;

use super::presets::ThemeId;

#[derive(Clone, Copy, Debug)]
pub struct SurfaceTokens {
    pub window_bg: Rgba,
    pub titlebar_bg: Rgba,
    pub tab_active_bg: Rgba,
    pub panel_bg: Rgba,
    pub head_bg: Rgba,
    pub seg_bg: Rgba,
    pub seg_thumb: Rgba,
    pub code_bg: Rgba,
    pub table_head_bg: Rgba,
    pub table_stripe: Rgba,
    pub metadata_bg: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct TextTokens {
    pub primary: Rgba,
    pub secondary: Rgba,
    pub muted: Rgba,
    pub metadata: Rgba,
    pub on_accent: Rgba,
    pub on_danger: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct BorderTokens {
    pub subtle: Rgba,
    pub strong: Rgba,
    pub rule: Rgba,
    pub heading_rule: Rgba,
    pub tab_divider: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct AccentTokens {
    pub primary: Rgba,
    pub soft: Rgba,
    pub danger: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct StateTokens {
    pub sel: Rgba,
    pub selected: Rgba,
    pub hover: Rgba,
    pub active: Rgba,
    pub find: Rgba,
    pub find_current: Rgba,
    pub tab_hover: Rgba,
    pub drop_zone_bg: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct SyntaxTokens {
    pub added: Rgba,
    pub removed: Rgba,
    pub string: Rgba,
    pub number: Rgba,
    pub type_name: Rgba,
    pub function: Rgba,
    pub property: Rgba,
    pub punct: Rgba,
    pub attribute: Rgba,
    pub tag: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct MarkdownTokens {
    pub inline_code_bg: Rgba,
    pub inline_code_border: Rgba,
    pub alerts: [Rgba; 5],
    pub mark_bg: Rgba,
    pub mark_fg: Rgba,
    pub mark_source_bg: Rgba,
    pub kbd_bg: Rgba,
    pub kbd_fg: Rgba,
    pub kbd_border: Rgba,
    pub footnote_bg: Rgba,
    pub footnote_fg: Rgba,
}

#[derive(Clone, Copy, Debug)]
pub struct OverlayTokens {
    pub tip_bg: Rgba,
    pub tip_fg: Rgba,
    pub backdrop_scrim: Rgba,
    pub shadow: Rgba,
    pub shadow_soft: Rgba,
    pub shadow_strong: Rgba,
    pub thumb_shadow: Rgba,
    pub find_bar_shadow: Rgba,
    pub floating_bar_bg: Rgba,
    pub floating_bar_border: Rgba,
    pub floating_bar_divider: Rgba,
    pub floating_bar_fg: Rgba,
    pub floating_bar_fg_muted: Rgba,
    pub floating_bar_hover: Rgba,
    pub floating_bar_active_bg: Rgba,
    pub floating_bar_active_fg: Rgba,
    pub floating_bar_danger_bg: Rgba,
    pub floating_bar_danger_fg: Rgba,
}

/// 全局主题结构体（实现 `gpui::Global`，通过 `cx.theme()` 读取）。
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub id: ThemeId,
    pub dark: bool,
    pub surfaces: SurfaceTokens,
    pub text: TextTokens,
    pub borders: BorderTokens,
    pub accent: AccentTokens,
    pub states: StateTokens,
    pub syntax: SyntaxTokens,
    pub markdown: MarkdownTokens,
    pub overlay: OverlayTokens,
}
