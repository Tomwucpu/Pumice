//! 独立大纲实体 `OutlineView` 与强类型事件 `OutlineEvent`。

pub mod model;
mod render;

use gpui::{Context, EventEmitter, IntoElement, Render, Window};

pub use model::{Entry, OutlineState};

use crate::ui::SmoothScrollHandle;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutlineEvent {
    JumpTo(usize),
}

pub struct OutlineView {
    entries: Vec<Entry>,
    state: OutlineState,
    top_offset: usize,
    scroll: SmoothScrollHandle,
}

impl Default for OutlineView {
    fn default() -> Self {
        Self::new()
    }
}

impl OutlineView {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            state: OutlineState::new(),
            top_offset: 0,
            scroll: SmoothScrollHandle::new(),
        }
    }

    /// 切换文档或重置内容前调用，使下一次大纲同步静默全折叠。
    pub fn prepare_reset(&mut self, cx: &mut Context<Self>) {
        self.entries.clear();
        self.top_offset = 0;
        self.state.prepare_reset();
        self.scroll.reset();
        cx.notify();
    }

    /// 同步后台解析产出的最新标题条目。
    pub fn sync(&mut self, entries: Vec<Entry>, cx: &mut Context<Self>) {
        self.entries = entries;
        self.state.sync(&self.entries);
        cx.notify();
    }

    /// 更新当前视口顶部对应的源文字节偏移，驱动大纲高亮联动。
    pub fn set_active_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.top_offset != offset {
            self.top_offset = offset;
            cx.notify();
        }
    }

    /// 侧栏隐藏或未停留在「大纲」页时仅静默记录视口偏移，不唤醒大纲重绘或动画。
    pub fn set_active_offset_silent(&mut self, offset: usize) {
        self.top_offset = offset;
    }

    /// 清除点击锁定态，恢复高亮随视口滚动联动。
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.state.clear_selection();
        cx.notify();
    }

    /// 侧栏收起或切回文件面板时清除残留悬停并重置滚动动画。
    pub fn clear_hover(&mut self, cx: &mut Context<Self>) {
        self.state.clear_hover();
        self.scroll.reset();
        cx.notify();
    }

    /// 切换回大纲面板或重新展开侧栏时触发一次按需同步重绘。
    pub fn wake_for_visible(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    /// 切换是否允许折叠和展开大纲视图。
    pub fn set_collapsible(&mut self, collapsible: bool, cx: &mut Context<Self>) {
        self.state
            .set_collapsible(collapsible, &self.entries, std::time::Instant::now());
        cx.notify();
    }
}

impl EventEmitter<OutlineEvent> for OutlineView {}

impl Render for OutlineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render::render_outline(self, window, cx)
    }
}
