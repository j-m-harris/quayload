//! Desktop interface for syncing a folder to an Android phone, and for browsing it.
//!
//!   quayload [computer-folder [phone-folder]]
//!
//! Folders given here replace the remembered ones. Builds with the `testing` feature also accept
//! `--virtual <folder>` first, which uses that folder as a simulated phone.

// Windows would otherwise open a console beside the window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod activity;
mod browse_view;
mod files;
mod main_view;
mod rows;
mod settings;
mod space_view;
mod view;
mod worker;

use gpui_kit::component::Theme;
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::*;
use main_view::{MainView, TITLE};
use quayload_sync::session::Source;
use settings::Settings;
use std::sync::Arc;

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    #[allow(unused_mut)]
    let mut source = Source::Usb;
    #[cfg(feature = "testing")]
    if args.next_if_eq("--virtual").is_some() {
        source = Source::Virtual(args.next().expect("--virtual needs a folder").into());
    }
    let mut settings = Settings::load();
    if let Some(local) = args.next() {
        settings.local = local;
    }
    if let Some(phone_folder) = args.next() {
        settings.phone_folder = phone_folder;
    }

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // The default hides them until something scrolls.
            Theme::set_scrollbar_mode(ScrollbarMode::Always, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1160.), px(780.)), cx)),
                window_min_size: Some(size(px(820.), px(520.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(TITLE.into()),
                    ..Default::default()
                }),
                app_id: Some("quayload".into()),
                icon: icon(),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| MainView::new(source, settings, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

/// Drawn from `assets/icon.svg` with `rsvg-convert -w 256 crates/app/assets/icon.svg -o crates/app/assets/icon.png`.
fn icon() -> Option<Arc<image::RgbaImage>> {
    let icon = image::load_from_memory(include_bytes!("../assets/icon.png")).ok()?;
    Some(Arc::new(icon.into_rgba8()))
}
