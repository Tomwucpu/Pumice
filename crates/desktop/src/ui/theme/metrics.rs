//! 界面字体、排版比例与布局尺寸度量常量。

pub const UI_FONT: &str = "Segoe UI Variable Text";
pub const MONO_FONT: &str = "Cascadia Code";
pub const EMOJI_FONT: &str = "Segoe UI Emoji";

pub const TITLEBAR_H: f32 = 40.;
pub const SIDEBAR_MIN_W: f32 = 200.;
pub const SIDEBAR_MAX_W: f32 = 480.;
pub const SIDEBAR_DEFAULT_W: f32 = 268.;
pub const SIDEBAR_FOOTER_H: f32 = 34.;
pub const LIBRARY_CARD_PAD: f32 = 10.;
pub const CONTENT_FOOTER_H: f32 = 30.;
pub const TABS_H: f32 = 32.;
pub const TOC_ROW_H: f32 = 27.;
pub const TREE_ROW_H: f32 = 26.;
pub const DOC_PAD_X: f32 = 36.;
pub const DOC_PAD_TOP: f32 = 58.;
pub const BODY_SIZE: f32 = 16.;
/// 正文行高按 1.6 倍字号。
pub const BODY_LINE: f32 = 25.6;
pub const FIND_H: f32 = 38.;
pub const FIELD_H: f32 = 32.;
pub const CODE_PAD_OUTER: f32 = 10.;
pub const CODE_PAD_TOP: f32 = 10.;
/// 语言标签已迁移到右上角悬浮工具条，底部留白与顶部保持一致。
pub const CODE_PAD_BOTTOM: f32 = CODE_PAD_TOP;
/// 代码块字号为正文的 0.9em。
pub const CODE_FONT_SIZE: f32 = 14.4;
pub const CODE_LINE_HEIGHT: f32 = 24.;
/// 行内代码、键盘按键与上下标相对父文本的字号缩放比例（对齐 Typora CSS）。
pub const INLINE_CODE_SCALE: f32 = 0.9;
pub const KBD_SCALE: f32 = 0.75;
pub const KBD_Y_SHIFT: f32 = -0.03;
pub const SUP_SUB_SCALE: f32 = 0.75;
/// 脚注引用上标胶囊尺寸与间距（对齐 Typora `sup.md-footnote`）。
pub const FOOTNOTE_REF_SCALE: f32 = 0.75;
pub const FOOTNOTE_REF_Y_SHIFT: f32 = -0.35;
pub const FOOTNOTE_REF_PAD_X: f32 = 4.0;
pub const FOOTNOTE_REF_MARGIN_X: f32 = 2.0;
/// 引用链接/脚注定义失焦态标签两侧留白（对齐 Typora `.md-def-name`）。
pub const DEF_LABEL_PAD_X: f32 = 10.0;
/// 行内代码、键盘按键、背景高亮与行内公式的左右内边距及外边距基准（px@16px）。
pub const INLINE_CODE_PAD_X: f32 = 4.;
pub const INLINE_CODE_MARGIN_X: f32 = 2.5;
pub const KBD_PAD_X: f32 = 5.5;
pub const KBD_MARGIN_X: f32 = 2.5;
pub const INLINE_BG_PAD_X: f32 = 2.5;
pub const INLINE_BG_MARGIN_X: f32 = 1.5;
pub const INLINE_MATH_MARGIN_X: f32 = 2.0;
/// 对齐 Typora 1.14.9（MathJax 4 `matchFontHeight` 匹配正文 x-height 与行内 `zoom: .95`）。
pub const MATH_DISPLAY_SCALE: f32 = 1.20;
pub const MATH_INLINE_SCALE: f32 = MATH_DISPLAY_SCALE * 0.95;
pub const CODE_GUTTER_PAD: f32 = 12.;

/// 编辑器内容缩放参数：文字与排版随 `text_scale`（基础字号比例 × 缩放倍率），
/// 图片与 Mermaid 图表仅随 `zoom_scale`（缩放倍率）缩放，不受「字体大小」影响。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorScale {
    pub text_scale: f32,
    pub zoom_scale: f32,
}

impl Default for EditorScale {
    fn default() -> Self {
        Self {
            text_scale: 1.0,
            zoom_scale: 1.0,
        }
    }
}

impl EditorScale {
    pub fn from_settings(display: &pumice_storage::AppearanceSettings) -> Self {
        let zoom_scale = display.effective_zoom_factor();
        let text_scale = (display.effective_base_font_px() / BODY_SIZE) * zoom_scale;
        Self {
            text_scale,
            zoom_scale,
        }
    }

    pub fn body_size(self) -> f32 {
        BODY_SIZE * self.text_scale
    }

    pub fn body_line(self) -> f32 {
        BODY_LINE * self.text_scale
    }

    pub fn code_font_size(self) -> f32 {
        CODE_FONT_SIZE * self.text_scale
    }

    pub fn code_line_height(self) -> f32 {
        CODE_LINE_HEIGHT * self.text_scale
    }

    pub fn heading(self, level: u8) -> (f32, f32) {
        let (size, line) = match level {
            1 => (36.0, 43.2),
            2 => (28.0, 34.3),
            3 => (24.0, 34.3),
            4 => (20.0, 28.0),
            5 => (16.0, 22.4),
            _ => (16.0, 22.4),
        };
        (size * self.text_scale, line * self.text_scale)
    }

    pub fn footnote_size(self) -> f32 {
        // 对齐 Typora `.footnotes { font-size: .9rem }`。
        BODY_SIZE * 0.9 * self.text_scale
    }

    pub fn list_indent(self) -> f32 {
        30.0 * self.text_scale
    }

    pub fn list_slot_w(self) -> f32 {
        30.0 * self.text_scale
    }

    pub fn inline_code_pad_x(self) -> f32 {
        INLINE_CODE_PAD_X * self.text_scale
    }

    pub fn grid_font_size(self) -> f32 {
        14.0 * self.text_scale
    }

    pub fn grid_row_line_h(self) -> f32 {
        22.4 * self.text_scale
    }

    pub fn cell_pad_x(self) -> f32 {
        12.0 * self.text_scale
    }

    pub fn cell_pad_y(self) -> f32 {
        8.0 * self.text_scale
    }

    pub fn block_metrics(self) -> pumice_core::blocks::BlockMetrics {
        pumice_core::blocks::BlockMetrics::scaled(self.text_scale)
    }
}

/// 窗口宽度决定正文列宽，侧栏仍可进一步限制可用空间。
pub fn doc_max_width(width: f32) -> f32 {
    if width >= 1800. {
        1200.
    } else if width >= 1400. {
        1024.
    } else {
        860.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_width_and_code_ratio_match_spec() {
        for (w, expected) in [
            (1399., 860.),
            (1400., 1024.),
            (1799., 1024.),
            (1800., 1200.),
        ] {
            assert_eq!(doc_max_width(w), expected);
        }
        let ratio = CODE_FONT_SIZE / BODY_SIZE;
        assert!((ratio - 0.9).abs() < 0.01);
        assert!(CODE_LINE_HEIGHT >= CODE_FONT_SIZE * 1.5);
        assert!((3. ..=5.).contains(&INLINE_CODE_PAD_X));
        assert!((MATH_DISPLAY_SCALE - 1.20).abs() < 1e-4);
        assert!((MATH_INLINE_SCALE - 1.14).abs() < 1e-4);
        assert_eq!(CODE_PAD_BOTTOM, CODE_PAD_TOP);
    }

    #[test]
    fn editor_scale_composes_font_size_and_zoom_independently() {
        let mut display = pumice_storage::AppearanceSettings::default();
        let default_scale = EditorScale::from_settings(&display);
        assert_eq!(default_scale, EditorScale::default());
        assert_eq!(default_scale.body_size(), BODY_SIZE);
        assert_eq!(default_scale.body_line(), BODY_LINE);
        assert_eq!(default_scale.heading(1), (36.0, 43.2));

        // 开启自定义字号 20px（1.25x）叠加 1.5x 缩放：文字 1.875x，媒体仅 1.5x。
        display.use_custom_font_size = true;
        display.custom_font_size = 20;
        display.zoom_factor = 1.5;
        let scaled = EditorScale::from_settings(&display);
        assert!((scaled.text_scale - 1.875).abs() < 1e-4);
        assert!((scaled.zoom_scale - 1.5).abs() < 1e-4);
        assert!((scaled.body_size() - 30.0).abs() < 1e-3);
        assert!((scaled.code_font_size() - CODE_FONT_SIZE * 1.875).abs() < 1e-3);
        assert!((scaled.block_metrics().heading - 16.0 * 1.875).abs() < 1e-3);
    }
}
