#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod features;
mod ui;

use std::path::PathBuf;

use gpui::{App, Application};
use pumice_storage::{Settings, Store};

fn main() {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    let initial_settings = Store::local()
        .ok()
        .and_then(|s| s.settings().ok())
        .unwrap_or_else(Settings::default);
    Application::new()
        .with_assets(ui::assets::Assets)
        .with_http_client(app::http::WinHttpClient::new())
        .run(move |cx: &mut App| {
            cx.set_global(ui::theme::light());
            app::AppHub::init(cx);
            app::bindings::apply(&initial_settings.shortcuts, cx);
            app::AppHub::open_workspace_window(app::WindowLaunch::Primary { initial }, cx);
            cx.activate(true);
        });
}
