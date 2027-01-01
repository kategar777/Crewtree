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
    if std::env::args().nth(1).as_deref() == Some(multiharness_core::approval::HELPER_FLAG) {
        return multiharness_core::approval::run_helper();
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
            // Small laptop screens get a window that fits inside them.
            let screen = cx
                .primary_display()
                .map_or(size(px(1440.), px(900.)), |display| display.bounds().size);
            let window = size(
                px(1280.).min(screen.width * 0.92),
                px(820.).min(screen.height * 0.88),
            );
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, window, cx)),
                window_min_size: Some(size(
                    px(640.).min(window.width),
                    px(420.).min(window.height),
                )),
                app_id: Some("multiharness".into()),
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
