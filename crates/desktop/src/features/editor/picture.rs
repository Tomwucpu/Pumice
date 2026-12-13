//! 编辑器内图片占位框与块/行内图片渲染。

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use gpui::{prelude::*, *};
use pumice_core::{Markdown, Selection};

use super::layout;
use crate::ui::{
    icons,
    theme::{ActiveTheme, Theme},
};

/// 宿主编辑器需提供图片路径解析、尺寸查询与选区聚焦能力。
pub trait PictureHost: Sized + 'static {
    fn resolve_picture(&self, target: &str) -> Option<PathBuf>;
    fn picture_size(&self, path: &Path) -> Option<(u32, u32)>;
    fn selected_picture(&self) -> Option<usize>;
    fn slice_doc(&self, range: Range<usize>) -> String;
    fn select_picture(
        &mut self,
        start: usize,
        alt_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
}

fn picture_placeholder(theme: Theme, alt: &str, target: &str, w: Pixels, h: Pixels) -> AnyElement {
    div()
        .w(w)
        .h(h)
        .rounded(px(6.))
        .border_1()
        .border_color(theme.borders.subtle)
        .bg(theme.surfaces.panel_bg)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .px(px(10.))
        .text_size(px(12.5))
        .text_color(theme.text.muted)
        .child(icons::icon(icons::FILE, 20., theme.text.muted))
        .child(if alt.trim().is_empty() {
            "图片无法显示".to_owned()
        } else {
            alt.to_owned()
        })
        .child(
            div()
                .max_w_full()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .text_color(theme.text.muted)
                .child(target.to_owned()),
        )
        .into_any_element()
}

/// 在已排版行容器末尾追加匹配的块级或行内图片装饰。
pub fn append_picture_decorations<H: PictureHost>(
    host: &H,
    mut line: Div,
    span: Range<usize>,
    revealed: &[Range<usize>],
    width: Pixels,
    theme: Theme,
    syntax: &Markdown,
    entity: &Entity<H>,
) -> Div {
    let pictures = &syntax.pictures[syntax
        .pictures
        .partition_point(|item| item.range.start < span.start)..];
    for picture in pictures
        .iter()
        .take_while(|item| item.range.start < span.end)
    {
        if !picture.block && revealed.contains(&picture.range) {
            continue;
        }
        let path = host.resolve_picture(&picture.target);
        let size = path.as_deref().and_then(|p| host.picture_size(p));
        let (w, h) = layout::picture_box(
            size,
            f32::from(width),
            layout::PICTURE_MAX_H,
            !picture.block,
        );
        let selected = host.selected_picture() == Some(picture.range.start);
        let owner = entity.clone();
        let start = picture.range.start;
        let alt = picture.alt_range(&host.slice_doc(picture.range.clone()));

        let mut frame = div()
            .id(("picture", start))
            .relative()
            .w(px(w))
            .h(px(h))
            .rounded(px(6.))
            .bg(theme.surfaces.panel_bg)
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                let alt_range = alt.clone();
                owner.update(cx, |this, cx| {
                    this.select_picture(start, alt_range, window, cx);
                });
            });
        if selected {
            frame = frame.border_2().border_color(theme.accent.primary);
        }

        let image = match path {
            Some(path) => {
                let alt_text = picture.alt.clone();
                let target = picture.target.clone();
                img(path)
                    .w(px(w))
                    .h(px(h))
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(move || {
                        picture_placeholder(theme, &alt_text, &target, px(w), px(h))
                    })
                    .into_any_element()
            }
            None => picture_placeholder(theme, &picture.alt, &picture.target, px(w), px(h)),
        };

        let frame = frame.child(image).into_any_element();
        line = line.child(if picture.block {
            div().w_full().flex().justify_center().child(frame)
        } else {
            div()
                .w_full()
                .flex()
                .justify_start()
                .py(px(2.))
                .child(frame)
        });
    }
    line
}

#[allow(dead_code)]
fn _use_theme_ext(_cx: &App) -> Theme {
    *_cx.theme()
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
