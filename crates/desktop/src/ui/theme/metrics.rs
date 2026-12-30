//! 界面字体、排版比例与布局尺寸度量常量。

pub const UI_FONT: &str = "Segoe UI Variable Text";
pub const MONO_FONT: &str = "Cascadia Code";
pub const EMOJI_FONT: &str = "Segoe UI Emoji";

pub const TITLEBAR_H: f32 = 40.;
pub const SIDEBAR_MIN_W: f32 = 200.;
pub const SIDEBAR_MAX_W: f32 = 480.;
pub const SIDEBAR_DEFAULT_W: f32 = 268.;
pub const SIDEBAR_FOOTER_H: f32 = 36.;
pub const SIDEBAR_TABS_H: f32 = 34.;
pub const LIBRARY_CARD_PAD: f32 = 10.;
pub const CONTENT_FOOTER_H: f32 = 30.;
pub const TABS_H: f32 = 32.;
pub const TOC_ROW_H: f32 = 29.;
pub const TREE_ROW_H: f32 = 28.;

/// 侧边栏统一字号与配套几何尺寸（仅作用于侧栏面板本体，不影响全局菜单与设置页）。
pub const SIDEBAR_FONT_TITLE: f32 = 14.5;
pub const SIDEBAR_FONT_BASE: f32 = 14.;
pub const SIDEBAR_FONT_SECONDARY: f32 = 13.5;
pub const SIDEBAR_FONT_EXT: f32 = 13.;
pub const SIDEBAR_FONT_META: f32 = 12.5;
pub const SIDEBAR_FONT_BADGE: f32 = 12.;

pub const SIDEBAR_SUMMARY_LINE_H: f32 = 19.;
pub const SIDEBAR_INLINE_FIELD_H: f32 = 26.;
pub const SIDEBAR_SEARCH_GROUP_H: f32 = 26.;
pub const SIDEBAR_SEARCH_LINE_NUM_W: f32 = 30.;
pub const SIDEBAR_FOOTER_BTN_H: f32 = 28.;

pub const SIDEBAR_ICON_LG: f32 = 15.;
pub const SIDEBAR_ICON_MD: f32 = 14.;
pub const SIDEBAR_ICON_SM: f32 = 13.5;
pub const SIDEBAR_CHEVRON_TREE: f32 = 9.;
pub const SIDEBAR_CHEVRON_OUTLINE: f32 = 10.;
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
        BODY_SIZE * self.text_scale
    }

    pub fn grid_row_line_h(self) -> f32 {
        BODY_LINE * self.text_scale
    }

    pub fn cell_pad_x(self) -> f32 {
        13.0 * self.text_scale
    }

    pub fn cell_pad_y(self) -> f32 {
        7.0 * self.text_scale
    }

    pub fn block_metrics(self) -> pumice_core::blocks::BlockMetrics {
        pumice_core::blocks::BlockMetrics::scaled(self.text_scale)
    }
}

pub const COMFORTABLE_WIDTH_RATIO: f32 = 0.68;
pub const COMFORTABLE_MIN_PX: f32 = 640.0;
pub const MIN_CONTENT_PX: f32 = 200.0;

/// 根据编辑区可用宽度、展示宽度模式、自定义百分比与左侧预留行号槽宽度计算整数像素的正文列宽。
/// 始终确保 `DOC_PAD_X * 2 + reserved_gutter_w + text_col_w <= pane_width`（在最小安全宽之上），
/// 保证铺满与窄分屏下开启实时行号时行号槽绝不被裁切。
pub fn resolve_doc_content_width(
    pane_width: f32,
    mode: pumice_storage::ContentWidthMode,
    custom_percent: u8,
    reserved_gutter_w: f32,
) -> f32 {
    let gutter = if reserved_gutter_w.is_finite() {
        reserved_gutter_w.max(0.0)
    } else {
        0.0
    };
    let pane = if pane_width.is_finite() {
        pane_width.max(0.0)
    } else {
        0.0
    };
    let max_text_w = (pane - DOC_PAD_X * 2.0 - gutter).max(MIN_CONTENT_PX);
    let raw = match mode {
        pumice_storage::ContentWidthMode::Full => max_text_w,
        pumice_storage::ContentWidthMode::Comfortable => (max_text_w * COMFORTABLE_WIDTH_RATIO)
            .max(max_text_w.min(COMFORTABLE_MIN_PX))
            .min(max_text_w),
        pumice_storage::ContentWidthMode::Custom => {
            let ratio = custom_percent.clamp(
                pumice_storage::MIN_CONTENT_WIDTH_PERCENT,
                pumice_storage::MAX_CONTENT_WIDTH_PERCENT,
            ) as f32
                / 100.0;
            (max_text_w * ratio).max(MIN_CONTENT_PX).min(max_text_w)
        }
    };
    raw.round()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_width_resolution_covers_presets_custom_and_live_gutter() {
        use pumice_storage::ContentWidthMode as Mode;

        // 1920px 单栏窗口：可用最大正文宽 = 1920 - 72 = 1848px
        assert_eq!(resolve_doc_content_width(1920., Mode::Full, 68, 0.), 1848.);
        assert_eq!(
            resolve_doc_content_width(1920., Mode::Comfortable, 68, 0.),
            (1848.0 * 0.68_f32).round()
        );
        assert_eq!(
            resolve_doc_content_width(1920., Mode::Custom, 50, 0.),
            924.
        );
        assert_eq!(
            resolve_doc_content_width(1920., Mode::Custom, 100, 0.),
            1848.
        );

        // 越界自定义百分比裁剪至 40%–100%。
        assert_eq!(
            resolve_doc_content_width(1072., Mode::Custom, 10, 0.),
            400.
        );
        assert_eq!(
            resolve_doc_content_width(1072., Mode::Custom, 150, 0.),
            1000.
        );

        // 窄屏 / 双栏分屏下「适合」保底 640px（不超过可用宽）。
        assert_eq!(
            resolve_doc_content_width(800., Mode::Comfortable, 68, 0.),
            640.
        );
        assert_eq!(
            resolve_doc_content_width(600., Mode::Comfortable, 68, 0.),
            528.
        );

        // 铺满 + 开启实时模式行号槽（如 52px）：自动扣除行号槽宽度，保证行号绝不被窗口裁切。
        let gutter = 52.0;
        let full_with_gutter = resolve_doc_content_width(1200., Mode::Full, 68, gutter);
        assert_eq!(full_with_gutter, 1200. - 72. - gutter);
        assert!(full_with_gutter + gutter + DOC_PAD_X * 2. <= 1200. + 0.5);

        // 极窄视口仍守住 200px 最小正文宽。
        assert_eq!(resolve_doc_content_width(220., Mode::Full, 68, 48.), 200.);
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
