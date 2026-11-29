//! Anvil Scribe cross-platform native desktop studio (Rust + GPUI).
//!
//! Launches a landscape-first, offline-by-default GPUI window with native macOS
//! vibrancy (`WindowBackgroundAppearance::Blurred`) and opaque fallback on
//! Linux/Windows.

mod audio;
mod core;
mod icons;
mod keychain;
mod scribe_client;
mod share;
mod text_input;
mod theme;
mod ui;

use gpui::{
    App, Application, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, point, prelude::*, px, size,
};

use crate::text_input::bind_text_input_keys;
use crate::ui::{AnvilScribeApp, Quit, bind_studio_keys};

fn main() {
    Application::new().run(|cx: &mut App| {
        bind_text_input_keys(cx);
        bind_studio_keys(cx);

        cx.on_action(|_: &Quit, cx| cx.quit());

        let bounds = Bounds::centered(None, size(px(1280.0), px(840.0)), cx);

        #[cfg(target_os = "macos")]
        let window_background = WindowBackgroundAppearance::Blurred;
        #[cfg(not(target_os = "macos"))]
        let window_background = WindowBackgroundAppearance::Opaque;

        #[cfg(target_os = "macos")]
        let titlebar = Some(TitlebarOptions {
            title: Some("Anvil Scribe".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.0), px(12.0))),
        });
        #[cfg(not(target_os = "macos"))]
        let titlebar = Some(TitlebarOptions {
            title: Some("Anvil Scribe".into()),
            appears_transparent: false,
            traffic_light_position: None,
        });

        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(820.0), px(560.0))),
                    titlebar,
                    window_background,
                    ..Default::default()
                },
                |_window, cx| cx.new(AnvilScribeApp::new),
            )
            .expect("failed to open Anvil Scribe window");

        window
            .update(cx, |view, window, cx| {
                view.focus_transcript(window, cx);
                cx.activate(true);
            })
            .expect("failed to focus Anvil Scribe window");
    });
}
