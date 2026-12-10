#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod anim;
mod block_view;
mod assets;
mod code_block;
mod editor;
mod field;
mod grid;
mod icons;
mod layout;
mod outline;
mod rows;
mod search;
mod settings_ui;
mod sidebar;
mod theme;
mod welcome;
mod workspace;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, px, size,
};

fn main() {
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            editor::bindings(cx);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(760.), px(520.))),
                    // 自绘 40px 标题栏：隐藏系统标题栏，仍保留系统边框与缩放命中区。
                    titlebar: Some(TitlebarOptions {
                        title: Some("Pumice".into()),
                        appears_transparent: true,
                        traffic_light_position: None,
                    }),
                    window_background: WindowBackgroundAppearance::Opaque,
                    ..Default::default()
                },
                move |window, cx| cx.new(|cx| workspace::Workspace::new(initial, window, cx)),
            )
            .expect("无法打开 Pumice 窗口");
            cx.activate(true);
        });
}
