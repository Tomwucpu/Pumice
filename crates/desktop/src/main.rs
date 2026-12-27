#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod features;
mod ui;

use std::path::PathBuf;

use gpui::{App, Application};

fn main() {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    Application::new()
        .with_assets(ui::assets::Assets)
        .with_http_client(app::http::WinHttpClient::new())
        .run(move |cx: &mut App| {
            cx.set_global(ui::theme::light());
            app::AppHub::init(cx);
            let shortcuts = app::AppHub::settings(cx).shortcuts.clone();
            app::bindings::apply(&shortcuts, cx);
            app::AppHub::open_workspace_window(app::WindowLaunch::Primary { initial }, cx);
            cx.activate(true);
        });
}
