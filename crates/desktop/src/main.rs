#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod editor;
mod field;
mod grid;
mod rows;
mod workspace;

use gpui::{App, AppContext, Application, Bounds, WindowBounds, WindowOptions, px, size};

fn main() {
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    Application::new().run(move |cx: &mut App| {
        editor::bindings(cx);
        let bounds = Bounds::centered(None, size(px(900.), px(650.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(520.), px(360.))),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| workspace::Workspace::new(initial, window, cx)),
        )
        .expect("无法打开 Pumice 窗口");
        cx.activate(true);
    });
}
