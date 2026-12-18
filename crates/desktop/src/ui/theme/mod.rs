//! GPUI `Global` 主题接入与 `ActiveTheme` 扩展 trait。

pub mod metrics;
pub mod presets;
pub mod shadows;
pub mod tokens;

use std::sync::Arc;

use gpui::{App, Context, Font, FontFeatures, FontWeight, Global, Hsla, Pixels, Rgba, px};

pub use metrics::{EditorScale, MONO_FONT, UI_FONT};
pub use presets::{dark, light, resolve_theme};
pub use tokens::*;

impl Global for Theme {}

/// 从 GPUI `App` 或 `Context<V>` 直接读取当前全局主题：`cx.theme()`。
pub trait ActiveTheme {
    fn theme(&self) -> &Theme;
}

impl ActiveTheme for App {
    fn theme(&self) -> &Theme {
        self.global::<Theme>()
    }
}

impl<V> ActiveTheme for Context<'_, V> {
    fn theme(&self) -> &Theme {
        self.global::<Theme>()
    }
}

/// 线性混合两个颜色，用于悬停过渡的文字与背景色。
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

    /// 返回开启 OpenType 等宽数字（`tnum`）的正文字体，用于列表序号纵向对齐。
    pub fn tabular_font(&self) -> Font {
        let mut f = gpui::font(UI_FONT);
        f.features = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
        f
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

    /// 标题字重：中文回退字体缺少可变字重，六级标题统一用 700。
    pub fn heading_weight(&self, _level: u8) -> FontWeight {
        FontWeight::BOLD
    }

    /// H6 与正文层次过近，用次级文字色拉开差距。
    pub fn heading_color(&self, level: u8) -> Rgba {
        if level >= 6 {
            self.text.secondary
        } else {
            self.text.primary
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabular_font_uses_ui_font_with_tnum_enabled() {
        let font = light().tabular_font();
        assert_eq!(font.family.as_ref(), UI_FONT);
        assert_eq!(font.features.tag_value_list(), [("tnum".to_string(), 1)]);
    }
}
