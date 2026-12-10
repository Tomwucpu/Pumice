use gpui::{FontWeight, Hsla, Pixels, Rgba, px, rgb, rgba};

/// 界面字体。Windows 11 自带 Segoe UI Variable，缺失时 DirectWrite 会回退到 Segoe UI。
pub const UI_FONT: &str = "Segoe UI Variable Text";
pub const MONO_FONT: &str = "Cascadia Code";

/// 尺寸常量，与原型 CSS 中的固定值一一对应。
pub mod metrics {
    pub const TITLEBAR_H: f32 = 40.;
    pub const SIDEBAR_MIN_W: f32 = 200.;
    pub const SIDEBAR_MAX_W: f32 = 480.;
    pub const SIDEBAR_DEFAULT_W: f32 = 268.;
    pub const SIDEBAR_FOOTER_H: f32 = 34.;
    pub const LIBRARY_CARD_PAD: f32 = 10.;
    pub const STATUSBAR_H: f32 = 32.;
    pub const TABS_H: f32 = 32.;
    pub const TOC_ROW_H: f32 = 27.;
    pub const TREE_ROW_H: f32 = 26.;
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
    pub const DOC_PAD_X: f32 = 36.;
    pub const DOC_PAD_TOP: f32 = 58.;
    pub const BODY_SIZE: f32 = 16.;
    /// 正文行高按 1.6 倍字号。
    pub const BODY_LINE: f32 = 25.6;
    pub const FIND_H: f32 = 38.;
    pub const FIELD_H: f32 = 32.;
    pub const CODE_PAD_OUTER: f32 = 10.;
    pub const CODE_PAD_TOP: f32 = 10.;
    pub const CODE_PAD_BOTTOM: f32 = 28.;
    /// 代码块字号为正文的 0.9em。
    pub const CODE_FONT_SIZE: f32 = 14.4;
    pub const CODE_LINE_HEIGHT: f32 = 24.;
    /// 行内代码、键盘按键与上下标相对父文本的字号缩放比例（对齐 Typora CSS）。
    pub const INLINE_CODE_SCALE: f32 = 0.9;
    pub const KBD_SCALE: f32 = 0.8;
    pub const SUP_SUB_SCALE: f32 = 0.75;
    /// 行内代码胶囊的左右内边距：间距由胶囊自身的内边距提供，
    /// 不再往显示文本里插空格（那样会污染显示与源文的映射）。
    pub const INLINE_CODE_PAD_X: f32 = 3.;
    pub const CODE_GUTTER_PAD: f32 = 12.;
}

/// 语义化配色令牌。
///
/// 数值取自 `docs/design/prototype.html` 的 `:root` 与
/// `html[data-theme="dark"]`，两套主题共用同一组字段，
/// 渲染层不再出现散落的 `rgb(0x…)`。
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,

    pub window_bg: Rgba,
    pub panel_bg: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,

    pub text: Rgba,
    pub text_2: Rgba,
    pub text_3: Rgba,

    pub accent: Rgba,
    pub accent_soft: Rgba,

    pub metadata_bg: Rgba,
    pub metadata_text: Rgba,
    pub code_bg: Rgba,
    pub inline_code_bg: Rgba,
    pub inline_code_border: Rgba,
    pub table_stripe: Rgba,
    pub alerts: [Rgba; 5],
    pub head_bg: Rgba,
    pub seg_bg: Rgba,
    pub seg_thumb: Rgba,

    /// 文本选区底色。
    pub sel: Rgba,
    /// 列表选中行底色。
    pub selected: Rgba,
    pub hover: Rgba,
    #[allow(dead_code)]
    pub active: Rgba,

    pub tip_bg: Rgba,
    pub tip_fg: Rgba,

    /// 分隔线。
    pub rule: Rgba,
    /// 一级标题下边线。
    pub heading_rule: Rgba,

    pub find: Rgba,
    pub find_current: Rgba,

    pub danger: Rgba,
    pub shadow: Rgba,

    pub syn_added: Rgba,
    pub syn_removed: Rgba,
    pub syn_string: Rgba,
    pub syn_number: Rgba,
    pub syn_type: Rgba,
    pub syn_function: Rgba,
    pub syn_property: Rgba,
    pub syn_punct: Rgba,
    pub syn_attribute: Rgba,
    pub syn_tag: Rgba,

    /// `==高亮==` 的记号笔底色与文字色，与查找命中区分开。
    pub mark_bg: Rgba,
    pub mark_fg: Rgba,
    /// `<kbd>` 键帽颜色。
    pub kbd_bg: Rgba,
    pub kbd_fg: Rgba,
    pub kbd_border: Rgba,
}

pub fn light() -> Theme {
    Theme {
        dark: false,
        metadata_bg: rgb(0xf7f7f7),
        metadata_text: rgb(0x777777),

        window_bg: rgb(0xffffff),
        panel_bg: rgb(0xf8f9fc),
        border: rgb(0xe3e6ed),
        border_strong: rgb(0xcdd3df),

        text: rgb(0x1b1f28),
        text_2: rgb(0x5a6272),
        text_3: rgb(0x89909f),

        accent: rgb(0x31508c),
        accent_soft: rgba(0x31508c17),

        code_bg: rgb(0xf5f7fb),
        inline_code_bg: rgb(0xedf1f7),
        inline_code_border: rgb(0xd6dce8),
        table_stripe: rgb(0xf6f8fb),
        alerts: [
            rgb(0x0969da),
            rgb(0x1a7f37),
            rgb(0x8250df),
            rgb(0x9a6700),
            rgb(0xcf222e),
        ],
        head_bg: rgb(0xedf0f8),
        seg_bg: rgb(0xecf0f7),
        seg_thumb: rgb(0xffffff),

        sel: rgb(0xc7d6f0),
        selected: rgb(0xdae3f5),
        hover: rgba(0x1822380c),
        active: rgba(0x18223813),

        tip_bg: rgb(0x262c38),
        tip_fg: rgb(0xf2f4f9),

        rule: rgb(0xe2e6ee),
        heading_rule: rgb(0xb8c0ce),

        find: rgba(0xffd04a57),
        find_current: rgba(0xffc13099),

        danger: rgb(0xc42b1c),
        shadow: rgba(0x1018284d),

        syn_added: rgb(0x176733),
        syn_removed: rgb(0xa52632),
        syn_string: rgb(0x5e7a46),
        syn_number: rgb(0x9a5b25),
        syn_type: rgb(0x2e6f73),
        syn_function: rgb(0x6f42c1),
        syn_property: rgb(0x0550ae),
        syn_punct: rgb(0x6a737d),
        syn_attribute: rgb(0x953800),
        syn_tag: rgb(0x116329),

        mark_bg: rgb(0xffff00),
        mark_fg: rgb(0x000000),
        kbd_bg: rgb(0xffffff),
        kbd_fg: rgb(0x242729),
        kbd_border: rgb(0xadb3b9),
    }
}

pub fn dark() -> Theme {
    Theme {
        dark: true,
        metadata_bg: rgb(0x282b31),
        metadata_text: rgb(0xb4b9c4),

        window_bg: rgb(0x181b20),
        panel_bg: rgb(0x1f2229),
        border: rgb(0x31363f),
        border_strong: rgb(0x49515f),

        text: rgb(0xe1e4ea),
        text_2: rgb(0x9ea5b3),
        text_3: rgb(0x6c7484),

        accent: rgb(0x7fa8e0),
        accent_soft: rgba(0x7fa8e021),

        code_bg: rgb(0x212630),
        inline_code_bg: rgb(0x282e39),
        inline_code_border: rgb(0x3a4250),
        table_stripe: rgb(0x242932),
        alerts: [
            rgb(0x58a6ff),
            rgb(0x56d364),
            rgb(0xbc8cff),
            rgb(0xe3b341),
            rgb(0xff7b72),
        ],
        head_bg: rgb(0x282e39),
        seg_bg: rgb(0x171a21),
        seg_thumb: rgb(0x2e3644),

        sel: rgb(0x2d4162),
        selected: rgb(0x28344d),
        hover: rgba(0xffffff0e),
        active: rgba(0xffffff17),

        tip_bg: rgb(0xeef1f7),
        tip_fg: rgb(0x181b20),

        rule: rgb(0x2f3542),
        heading_rule: rgb(0x555e6e),

        find: rgba(0xffcd502b),
        find_current: rgba(0xffc84652),

        danger: rgb(0xc42b1c),
        shadow: rgba(0x00000094),

        syn_added: rgb(0x83d999),
        syn_removed: rgb(0xff969c),
        syn_string: rgb(0xa6b77f),
        syn_number: rgb(0xd49b6a),
        syn_type: rgb(0x7cb8bc),
        syn_function: rgb(0xb392f0),
        syn_property: rgb(0x79b8ff),
        syn_punct: rgb(0x8b949e),
        syn_attribute: rgb(0xffab70),
        syn_tag: rgb(0x7ec27a),

        mark_bg: rgb(0xd3d40e),
        mark_fg: rgb(0x181b20),
        kbd_bg: rgb(0x2f353f),
        kbd_fg: rgb(0xf0f2f5),
        kbd_border: rgb(0x525a67),
    }
}

/// 线性混合两个颜色，用于悬停过渡的文字色。
pub fn mix(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0., 1.);
    Rgba {
        r: from.r + (to.r - from.r) * t,
        g: from.g + (to.g - from.g) * t,
        b: from.b + (to.b - from.b) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

/// 按比例压低颜色的不透明度，用于叠色背景。
pub fn fade(color: Rgba, alpha: f32) -> Hsla {
    let color: Hsla = color.into();
    color.opacity(alpha)
}

impl Theme {
    pub fn font(&self) -> &'static str {
        UI_FONT
    }

    pub fn mono(&self) -> &'static str {
        MONO_FONT
    }

    /// 标题字号与行高：六级递减，H4 起回落到接近正文的大小。
    pub fn heading(&self, level: u8) -> (Pixels, Pixels) {
        match level {
            1 => (px(36.), px(43.2)),
            2 => (px(28.), px(34.3)),
            3 => (px(24.), px(34.3)),
            4 => (px(20.), px(28.)),
            5 => (px(16.), px(22.4)),
            _ => (px(16.), px(22.4)),
        }
    }

    /// 标题字重：中文回退字体缺少可变字重，620/630 之类的中间值只会被合成，
    /// 观感与粗细都不稳定，六级标题统一用 700。
    pub fn heading_weight(&self, _level: u8) -> FontWeight {
        FontWeight::BOLD
    }

    /// H6 与正文层次过近，用次级文字色拉开差距。
    pub fn heading_color(&self, level: u8) -> Rgba {
        if level >= 6 { self.text_2 } else { self.text }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_metrics_match_typora_defaults() {
        // 正文 16px、行高 1.6–1.75 倍字号。
        let ratio = metrics::BODY_LINE / metrics::BODY_SIZE;
        assert!((1.6..=1.75).contains(&ratio), "正文行高倍数 {ratio}");
        // 正文列宽约 45em，接近 Typora 默认的 50em。
        let content = metrics::doc_max_width(1280.) - metrics::DOC_PAD_X * 2.;
        assert!((700. ..=860.).contains(&content), "正文列宽 {content}");
    }

    #[test]
    fn responsive_width_and_heading_metrics() {
        for (w, expected) in [
            (1399., 860.),
            (1400., 1024.),
            (1799., 1024.),
            (1800., 1200.),
        ] {
            assert_eq!(metrics::doc_max_width(w), expected);
        }
        for t in [light(), dark()] {
            for (i, (size, height)) in [
                (36., 43.2),
                (28., 34.3),
                (24., 34.3),
                (20., 28.),
                (16., 22.4),
                (16., 22.4),
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(t.heading(i as u8 + 1), (px(size), px(height)));
            }
        }
    }

    #[test]
    fn code_block_font_is_ninety_percent_of_body() {
        let ratio = metrics::CODE_FONT_SIZE / metrics::BODY_SIZE;
        assert!((ratio - 0.9).abs() < 0.01, "代码块字号比例 {ratio}");
        assert!(metrics::CODE_LINE_HEIGHT >= metrics::CODE_FONT_SIZE * 1.5);
        // 行内代码内边距按 Typora 的 3–4px 取值。
        assert!((3. ..=4.).contains(&metrics::INLINE_CODE_PAD_X));
    }

    #[test]
    fn heading_weight_avoids_synthesized_intermediate_weights() {
        let theme = light();
        // 中文回退字体没有可变字重，六级标题统一 700，避免合成粗细。
        for level in 1..=6 {
            assert_eq!(theme.heading_weight(level), FontWeight::BOLD);
        }
    }

    #[test]
    fn heading_rule_has_stronger_contrast_than_rule() {
        for theme in [light(), dark()] {
            let bg = theme.window_bg;
            let rule_dist = (theme.rule.r - bg.r).abs()
                + (theme.rule.g - bg.g).abs()
                + (theme.rule.b - bg.b).abs();
            let heading_dist = (theme.heading_rule.r - bg.r).abs()
                + (theme.heading_rule.g - bg.g).abs()
                + (theme.heading_rule.b - bg.b).abs();
            assert!(
                heading_dist > rule_dist,
                "H1 下边线应比普通分割线更明显 (heading={heading_dist}, rule={rule_dist})"
            );
        }
    }
}
