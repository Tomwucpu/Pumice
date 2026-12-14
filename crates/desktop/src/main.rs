#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod features;
mod ui;

use std::path::PathBuf;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowOptions, px, size,
};

fn main() {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    Application::new()
        .with_assets(ui::assets::Assets)
        .with_http_client(app::http::WinHttpClient::new())
        .run(move |cx: &mut App| {
            cx.set_global(ui::theme::light());
            app::bindings::register(cx);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Pumice".into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    window_decorations: Some(WindowDecorations::Client),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| app::Workspace::new(initial, window, cx)),
            )
            .expect("打开主窗口失败");
            cx.activate(true);
        });
}
