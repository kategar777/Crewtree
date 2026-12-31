#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod anim;
mod app;
mod assets;
mod palette;
mod views;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;

fn main() -> anyhow::Result<()> {
    // Claude Code starts us again like this to ask for permission.
    if std::env::args().nth(1).as_deref() == Some(switchyard_core::approval::HELPER_FLAG) {
        return switchyard_core::approval::run_helper();
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let handle = runtime.handle().clone();
    let store = app::open_store()?;

    gpui_kit::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            if let Err(error) = assets::load_fonts(cx) {
                eprintln!("Couldn't load the fonts: {error:#}");
            }
            Theme::change(ThemeMode::Dark, None, cx);
            palette::apply(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(820.)), cx)),
                window_min_size: Some(size(px(760.), px(520.))),
                app_id: Some("switchyard".into()),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| app::App::new(store, handle, window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}
