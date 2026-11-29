//! Anvil Scribe cross-platform native desktop studio (Rust + GPUI).
//!
//! Launches a landscape-first, offline-by-default GPUI window with native macOS
//! vibrancy (`WindowBackgroundAppearance::Blurred`), native macOS menu bar,
//! persistent non-secret local preferences, and opaque fallback on Linux/Windows.

mod audio;
mod core;
mod icons;
mod keychain;
mod scribe_client;
mod settings_store;
mod share;
mod text_input;
mod theme;
mod ui;

use gpui::{
    App, Application, Bounds, Menu, MenuItem, OsAction, SystemMenuType, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, point, prelude::*, px, size,
};

use crate::text_input::bind_text_input_keys;
use crate::ui::{
    AnvilScribeApp, CopyActivePage, ImportAudioAction, NewMemoAction, OpenAbout, OpenSettings,
    QuitApp, SwitchCompose, SwitchHistory, SwitchProfiles, ToggleRecordAction, ToggleThemeAction,
    ZoomInAction, ZoomOutAction, ZoomResetAction, bind_studio_keys,
};

fn build_native_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "Anvil Scribe".into(),
            items: vec![
                MenuItem::action("About Anvil Scribe", OpenAbout),
                MenuItem::action("Settings\u{2026}", OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit Anvil Scribe", QuitApp),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Memo", NewMemoAction),
                MenuItem::action("Record / Stop", ToggleRecordAction),
                MenuItem::action("Import Audio\u{2026}", ImportAudioAction),
            ],
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Cut", text_input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", text_input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", text_input::Paste, OsAction::Paste),
                MenuItem::os_action("Select All", text_input::SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action("Copy Notebook Page", CopyActivePage),
            ],
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Compose", SwitchCompose),
                MenuItem::action("History", SwitchHistory),
                MenuItem::action("Profiles", SwitchProfiles),
                MenuItem::separator(),
                MenuItem::action("Toggle Appearance", ToggleThemeAction),
                MenuItem::action("Increase Text Size", ZoomInAction),
                MenuItem::action("Decrease Text Size", ZoomOutAction),
                MenuItem::action("Reset Text Size", ZoomResetAction),
            ],
        },
    ]
}

fn main() {
    Application::new().run(|cx: &mut App| {
        bind_text_input_keys(cx);
        bind_studio_keys(cx);
        cx.set_menus(build_native_menus());

        cx.on_action(|_: &QuitApp, cx| cx.quit());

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
                view.apply_initial_window_state(window, cx);
                view.focus_transcript(window, cx);
                cx.activate(true);
            })
            .expect("failed to focus Anvil Scribe window");
    });
}
