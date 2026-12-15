//! 界面字体、排版比例与布局尺寸度量常量。

pub const UI_FONT: &str = "Segoe UI Variable Text";
pub const MONO_FONT: &str = "Cascadia Code";

pub const TITLEBAR_H: f32 = 40.;
pub const SIDEBAR_MIN_W: f32 = 200.;
pub const SIDEBAR_MAX_W: f32 = 480.;
pub const SIDEBAR_DEFAULT_W: f32 = 268.;
pub const SIDEBAR_FOOTER_H: f32 = 34.;
pub const LIBRARY_CARD_PAD: f32 = 10.;
pub const CONTENT_FOOTER_H: f32 = 30.;
pub const CONTENT_FOOTER_WIDE_W: f32 = 1000.;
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
pub const KBD_SCALE: f32 = 0.8;
pub const SUP_SUB_SCALE: f32 = 0.75;
/// 行内代码胶囊的左右内边距。
pub const INLINE_CODE_PAD_X: f32 = 3.;
pub const CODE_GUTTER_PAD: f32 = 12.;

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
        assert!((3. ..=4.).contains(&INLINE_CODE_PAD_X));
        assert_eq!(CODE_PAD_BOTTOM, CODE_PAD_TOP);
    }
}
