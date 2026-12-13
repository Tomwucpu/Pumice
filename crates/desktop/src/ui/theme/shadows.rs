//! 统一阴影预设，消除散落的手写 `BoxShadow`。

use gpui::{BoxShadow, point, px};

use super::tokens::Theme;

impl Theme {
    /// 浮层菜单、语言候选弹窗与 Toast 阴影。
    pub fn shadow_popover(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.overlay.shadow.into(),
            offset: point(px(0.), px(10.)),
            blur_radius: px(28.),
            spread_radius: px(-8.),
        }]
    }

    /// 居中模态框与命令面板双层阴影。
    pub fn shadow_modal(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: self.overlay.shadow.into(),
                offset: point(px(0.), px(18.)),
                blur_radius: px(44.),
                spread_radius: px(-12.),
            },
            BoxShadow {
                color: self.overlay.shadow_soft.into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(3.),
                spread_radius: px(0.),
            },
        ]
    }

    /// 表格悬浮操作条与行列拖拽预览切片阴影。
    pub fn shadow_floating_bar(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: self.overlay.shadow_strong.into(),
                offset: point(px(0.), px(12.)),
                blur_radius: px(28.),
                spread_radius: px(-8.),
            },
            BoxShadow {
                color: self.overlay.shadow_soft.into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
            },
        ]
    }

    /// 拖拽抓手胶囊、侧栏底栏与拖拽徽标轻阴影。
    pub fn shadow_card(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.overlay.shadow.into(),
            offset: point(px(0.), px(4.)),
            blur_radius: px(12.),
            spread_radius: px(-3.),
        }]
    }

    /// 侧栏顶部查找条底部阴影。
    pub fn shadow_find_bar(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.overlay.find_bar_shadow.into(),
            offset: point(px(0.), px(3.)),
            blur_radius: px(10.),
            spread_radius: px(-4.),
        }]
    }

    /// 侧栏底栏顶边微阴影。
    pub fn shadow_footer(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.overlay.shadow_soft.into(),
            offset: point(px(0.), px(-2.)),
            blur_radius: px(8.),
            spread_radius: px(-2.),
        }]
    }

    /// 分段切换滑块投影。
    pub fn shadow_thumb(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.overlay.thumb_shadow.into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
        }]
    }

    /// 输入框聚焦光环。
    pub fn shadow_focus_ring(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.accent.soft.into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(6.),
            spread_radius: px(3.),
        }]
    }
}
