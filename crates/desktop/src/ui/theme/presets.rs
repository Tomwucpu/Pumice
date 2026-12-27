//! 主题预设枚举与注册表（Light / Dark），支持根据系统外观解析活动主题。

use gpui::{Window, WindowAppearance, rgb, rgba};
use pumice_storage::Appearance;

use super::tokens::{
    AccentTokens, BorderTokens, MarkdownTokens, OverlayTokens, StateTokens, SurfaceTokens,
    SyntaxTokens, TextTokens, Theme,
};

/// 主题标识；新增配色只需在此追加变体并在 `PRESETS` 注册。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeId {
    Light,
    Dark,
}

/// 主题预设注册表条目。
pub struct ThemePreset {
    pub id: ThemeId,
    pub name: &'static str,
    pub build: fn() -> Theme,
}

pub const PRESETS: &[ThemePreset] = &[
    ThemePreset {
        id: ThemeId::Light,
        name: "Light",
        build: light,
    },
    ThemePreset {
        id: ThemeId::Dark,
        name: "Dark",
        build: dark,
    },
];

pub fn preset(id: ThemeId) -> Theme {
    PRESETS
        .iter()
        .find(|p| p.id == id)
        .map(|p| (p.build)())
        .unwrap_or_else(light)
}

pub fn resolve_theme(appearance: Appearance, window: &Window) -> Theme {
    let id = match appearance {
        Appearance::Light => ThemeId::Light,
        Appearance::Dark => ThemeId::Dark,
        Appearance::System => match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeId::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeId::Light,
        },
    };
    preset(id)
}

pub fn light() -> Theme {
    Theme {
        id: ThemeId::Light,
        dark: false,
        surfaces: SurfaceTokens {
            window_bg: rgb(0xffffff),
            titlebar_bg: rgb(0xf1f4f9),
            tab_active_bg: rgb(0xffffff),
            panel_bg: rgb(0xf8f9fc),
            head_bg: rgb(0xedf0f8),
            seg_bg: rgb(0xecf0f7),
            seg_thumb: rgb(0xffffff),
            code_bg: rgb(0xf5f7fb),
            table_stripe: rgb(0xf6f8fb),
            metadata_bg: rgb(0xf7f7f7),
        },
        text: TextTokens {
            primary: rgb(0x1b1f28),
            secondary: rgb(0x5a6272),
            muted: rgb(0x89909f),
            metadata: rgb(0x777777),
            on_accent: rgb(0xffffff),
            on_danger: rgb(0xffffff),
        },
        borders: BorderTokens {
            subtle: rgb(0xe3e6ed),
            strong: rgb(0xcdd3df),
            rule: rgb(0xe2e6ee),
            heading_rule: rgb(0xb8c0ce),
            tab_divider: rgba(0x1b1f281c),
        },
        accent: AccentTokens {
            primary: rgb(0x31508c),
            soft: rgba(0x31508c17),
            danger: rgb(0xc42b1c),
        },
        states: StateTokens {
            sel: rgb(0xc7d6f0),
            selected: rgb(0xdae3f5),
            hover: rgba(0x1822380c),
            active: rgba(0x18223813),
            find: rgba(0xffd04a57),
            find_current: rgba(0xffc13099),
            tab_hover: rgba(0x1822380d),
            drop_zone_bg: rgba(0x31508c14),
        },
        syntax: SyntaxTokens {
            added: rgb(0x176733),
            removed: rgb(0xa52632),
            string: rgb(0x5e7a46),
            number: rgb(0x9a5b25),
            type_name: rgb(0x2e6f73),
            function: rgb(0x6f42c1),
            property: rgb(0x0550ae),
            punct: rgb(0x6a737d),
            attribute: rgb(0x953800),
            tag: rgb(0x116329),
        },
        markdown: MarkdownTokens {
            inline_code_bg: rgb(0xedf1f7),
            inline_code_border: rgb(0xd6dce8),
            alerts: [
                rgb(0x0969da),
                rgb(0x1f883d),
                rgb(0x8250df),
                rgb(0x9a6700),
                rgb(0xcf222e),
            ],
            mark_bg: rgb(0xffff00),
            mark_fg: rgb(0x000000),
            kbd_bg: rgb(0xffffff),
            kbd_fg: rgb(0x242729),
            kbd_border: rgb(0xadb3b9),
            footnote_bg: rgba(0xe8ecf3cc),
            footnote_fg: rgb(0x4b5360),
        },
        overlay: OverlayTokens {
            tip_bg: rgb(0x262c38),
            tip_fg: rgb(0xf2f4f9),
            backdrop_scrim: rgba(0x0000004d),
            shadow: rgba(0x1018284d),
            shadow_soft: rgba(0x0000001a),
            shadow_strong: rgba(0x00000055),
            thumb_shadow: rgba(0x10182821),
            find_bar_shadow: rgba(0x1214181a),
            floating_bar_bg: rgb(0x262c38),
            floating_bar_border: rgba(0xffffff16),
            floating_bar_divider: rgba(0xffffff1a),
            floating_bar_fg: rgb(0xf2f4f9),
            floating_bar_fg_muted: rgb(0x9ea5b3),
            floating_bar_hover: rgba(0xffffff14),
            floating_bar_active_bg: rgba(0x7fa8e02e),
            floating_bar_active_fg: rgb(0xa9c8f5),
            floating_bar_danger_bg: rgba(0xc42b1c2e),
            floating_bar_danger_fg: rgb(0xf28b82),
        },
    }
}

pub fn dark() -> Theme {
    Theme {
        id: ThemeId::Dark,
        dark: true,
        surfaces: SurfaceTokens {
            window_bg: rgb(0x181b20),
            titlebar_bg: rgb(0x14171d),
            tab_active_bg: rgb(0x272d38),
            panel_bg: rgb(0x1f2229),
            head_bg: rgb(0x282e39),
            seg_bg: rgb(0x171a21),
            seg_thumb: rgb(0x2e3644),
            code_bg: rgb(0x212630),
            table_stripe: rgb(0x242932),
            metadata_bg: rgb(0x282b31),
        },
        text: TextTokens {
            primary: rgb(0xe1e4ea),
            secondary: rgb(0x9ea5b3),
            muted: rgb(0x6c7484),
            metadata: rgb(0xb4b9c4),
            on_accent: rgb(0xffffff),
            on_danger: rgb(0xffffff),
        },
        borders: BorderTokens {
            subtle: rgb(0x31363f),
            strong: rgb(0x49515f),
            rule: rgb(0x2f3542),
            heading_rule: rgb(0x555e6e),
            tab_divider: rgba(0xffffff1a),
        },
        accent: AccentTokens {
            primary: rgb(0x7fa8e0),
            soft: rgba(0x7fa8e021),
            danger: rgb(0xc42b1c),
        },
        states: StateTokens {
            sel: rgb(0x2d4162),
            selected: rgb(0x28344d),
            hover: rgba(0xffffff0e),
            active: rgba(0xffffff17),
            find: rgba(0xffcd502b),
            find_current: rgba(0xffc84652),
            tab_hover: rgba(0xffffff0e),
            drop_zone_bg: rgba(0x7fa8e01c),
        },
        syntax: SyntaxTokens {
            added: rgb(0x83d999),
            removed: rgb(0xff969c),
            string: rgb(0xa6b77f),
            number: rgb(0xd49b6a),
            type_name: rgb(0x7cb8bc),
            function: rgb(0xb392f0),
            property: rgb(0x79b8ff),
            punct: rgb(0x8b949e),
            attribute: rgb(0xffab70),
            tag: rgb(0x7ec27a),
        },
        markdown: MarkdownTokens {
            inline_code_bg: rgb(0x282e39),
            inline_code_border: rgb(0x3a4250),
            alerts: [
                rgb(0x2f81f7),
                rgb(0x1f883d),
                rgb(0xa371f7),
                rgb(0xd29922),
                rgb(0xcf222e),
            ],
            mark_bg: rgb(0xd3d40e),
            mark_fg: rgb(0x181b20),
            kbd_bg: rgb(0x2f353f),
            kbd_fg: rgb(0xf0f2f5),
            kbd_border: rgb(0x525a67),
            footnote_bg: rgb(0x454d5c),
            footnote_fg: rgb(0xd8dde6),
        },
        overlay: OverlayTokens {
            tip_bg: rgb(0xeef1f7),
            tip_fg: rgb(0x181b20),
            backdrop_scrim: rgba(0x0000004d),
            shadow: rgba(0x00000094),
            shadow_soft: rgba(0x00000024),
            shadow_strong: rgba(0x00000055),
            thumb_shadow: rgba(0x00000073),
            find_bar_shadow: rgba(0x00000059),
            floating_bar_bg: rgb(0x242933),
            floating_bar_border: rgba(0xffffff16),
            floating_bar_divider: rgba(0xffffff1a),
            floating_bar_fg: rgb(0xf2f4f9),
            floating_bar_fg_muted: rgb(0x9ea5b3),
            floating_bar_hover: rgba(0xffffff14),
            floating_bar_active_bg: rgba(0x7fa8e02e),
            floating_bar_active_fg: rgb(0xa9c8f5),
            floating_bar_danger_bg: rgba(0xc42b1c2e),
            floating_bar_danger_fg: rgb(0xf28b82),
        },
    }
}

#[cfg(test)]
mod tests {
    use gpui::{FontWeight, px};

    use super::*;
    use crate::ui::theme::metrics;

    #[test]
    fn all_presets_register_and_build() {
        assert!(PRESETS.iter().any(|p| p.id == ThemeId::Light));
        assert!(PRESETS.iter().any(|p| p.id == ThemeId::Dark));
        assert!(!preset(ThemeId::Light).dark);
        assert!(preset(ThemeId::Dark).dark);
    }

    #[test]
    fn heading_rule_has_stronger_contrast_than_rule() {
        for theme in [light(), dark()] {
            let bg = theme.surfaces.window_bg;
            let dist = |c: gpui::Rgba| (c.r - bg.r).abs() + (c.g - bg.g).abs() + (c.b - bg.b).abs();
            let rule_dist = dist(theme.borders.rule);
            let heading_dist = dist(theme.borders.heading_rule);
            assert!(
                heading_dist > rule_dist,
                "H1 下边线应比普通分割线更明显 (heading={heading_dist}, rule={rule_dist})"
            );
        }
    }

    #[test]
    fn body_and_heading_metrics_stay_calibrated() {
        let ratio = metrics::BODY_LINE / metrics::BODY_SIZE;
        assert!((1.6..=1.75).contains(&ratio), "正文行高倍数 {ratio}");
        let content = metrics::doc_max_width(1280.) - metrics::DOC_PAD_X * 2.;
        assert!((700. ..=860.).contains(&content), "正文列宽 {content}");
        for theme in [light(), dark()] {
            assert_eq!(theme.heading(1), (px(36.), px(43.2)));
            assert_eq!(theme.heading(6), (px(16.), px(22.4)));
            assert_eq!(theme.heading_weight(1), FontWeight::BOLD);
        }
    }
}
