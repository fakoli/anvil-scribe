//! Anvil Scribe v3 Dark & Light design tokens for GPUI.
//!
//! Mirrors the exact Anvil Serving obsidian/slate + Forge Amber + Anvil Cyan
//! palette, Apple-inspired translucent Liquid Glass surfaces, and warm vellum /
//! ivory Notebook Draft sheet tokens.

use gpui::{BoxShadow, Hsla, point, px, rgb, rgba};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub mode: ThemeMode,
    /// Root window canvas (translucent on macOS with `WindowBackgroundAppearance::Blurred`).
    pub window_bg: Hsla,
    /// Solid base background for inputs & cards.
    pub bg: Hsla,
    /// Frosted Liquid Glass container surface.
    pub glass: Hsla,
    /// Elevated glass surface (buttons, active tab, pills).
    pub glass_strong: Hsla,
    /// Top specular highlight border/accent.
    pub glass_specular: Hsla,
    /// Flat secondary surface.
    pub surface: Hsla,
    /// Raised hover/pill surface.
    pub raised: Hsla,
    /// Subtle structural border.
    pub border: Hsla,
    /// Strong input/button border.
    pub border_strong: Hsla,
    /// Primary body ink.
    pub text: Hsla,
    /// Muted secondary ink.
    pub muted: Hsla,
    /// Anvil Cyan interactive accent / focus ring.
    pub link: Hsla,
    /// Forge Amber primary brand CTA fill.
    pub brand: Hsla,
    /// Brand text accent (eyebrows, icon stroke).
    pub brand_text: Hsla,
    /// Brand hover fill.
    pub brand_hover: Hsla,
    /// Ink rendered on top of Forge Amber CTA (`#1b1204` dark / `#ffffff` light).
    pub brand_ink: Hsla,
    /// Soft brand tint for active cards, pills, and mark badge.
    pub brand_tint: Hsla,
    /// Brand border tint.
    pub brand_border: Hsla,
    /// Success semantic color.
    pub good: Hsla,
    /// Warning semantic color.
    pub warn: Hsla,
    /// Warning border tint.
    pub warn_border: Hsla,
    /// Danger / error semantic color.
    pub bad: Hsla,
    /// Danger subtle background tint.
    pub bad_tint: Hsla,
    /// Disabled surface & text.
    pub disabled_bg: Hsla,
    pub disabled_text: Hsla,
    /// Editorial Notebook Draft outer sheet.
    pub nb_sheet: Hsla,
    /// Editorial Notebook writing paper surface.
    pub nb_paper: Hsla,
    /// Editorial Notebook outer border.
    pub nb_border: Hsla,
    /// Editorial Notebook subtle divider rule.
    pub nb_rule: Hsla,
    /// Very faint horizontal ruled notebook paper lines.
    pub nb_ruled_line: Hsla,
    /// Editorial Notebook warm amber left spine margin rule.
    pub nb_margin: Hsla,
    /// Notebook inactive page tab fill.
    pub nb_tab_idle: Hsla,
    /// Text selection highlight fill.
    pub selection: Hsla,
    /// Segmented tab bar track background.
    pub tab_track: Hsla,
    /// Floating dropdown menu surface.
    pub popover_bg: Hsla,
}

impl Theme {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    pub fn dark() -> Self {
        #[cfg(target_os = "macos")]
        let window_bg = rgba(0x0a0e13d8).into();
        #[cfg(not(target_os = "macos"))]
        let window_bg = rgb(0x0a0e13).into();

        Self {
            mode: ThemeMode::Dark,
            window_bg,
            bg: rgb(0x0a0e13).into(),
            glass: rgba(0x10161dc8).into(),
            glass_strong: rgba(0x161e27e2).into(),
            glass_specular: rgba(0xffffff1c).into(),
            surface: rgb(0x10161d).into(),
            raised: rgb(0x161e27).into(),
            border: rgba(0x94a3b829).into(),
            border_strong: rgba(0x94a3b84d).into(),
            text: rgb(0xe9eef3).into(),
            muted: rgb(0x9dacb9).into(),
            link: rgb(0x62cfdd).into(),
            brand: rgb(0xffb454).into(),
            brand_text: rgb(0xffb454).into(),
            brand_hover: rgb(0xffc375).into(),
            brand_ink: rgb(0x1b1204).into(),
            brand_tint: rgba(0xffb45426).into(),
            brand_border: rgba(0xffb4546e).into(),
            good: rgb(0x4fd1a1).into(),
            warn: rgb(0xf5b759).into(),
            warn_border: rgba(0xf5b7597a).into(),
            bad: rgb(0xff8593).into(),
            bad_tint: rgba(0xff85931f).into(),
            disabled_bg: rgb(0x131a22).into(),
            disabled_text: rgb(0x6c7a88).into(),
            nb_sheet: rgba(0x12171ff0).into(),
            nb_paper: rgb(0x141a23).into(),
            nb_border: rgba(0xffb45430).into(),
            nb_rule: rgba(0x94a3b824).into(),
            nb_ruled_line: rgba(0x94a3b80d).into(),
            nb_margin: rgba(0xffb45457).into(),
            nb_tab_idle: rgba(0x161e27b8).into(),
            selection: rgba(0x62cfdd38).into(),
            tab_track: rgba(0x0a0e1390).into(),
            popover_bg: rgb(0x131a23).into(),
        }
    }

    pub fn light() -> Self {
        #[cfg(target_os = "macos")]
        let window_bg = rgba(0xf7f9fbe0).into();
        #[cfg(not(target_os = "macos"))]
        let window_bg = rgb(0xffffff).into();

        Self {
            mode: ThemeMode::Light,
            window_bg,
            bg: rgb(0xffffff).into(),
            glass: rgba(0xf6f8fad0).into(),
            glass_strong: rgba(0xffffffeb).into(),
            glass_specular: rgba(0xffffffe6).into(),
            surface: rgb(0xf6f8fa).into(),
            raised: rgb(0xeef2f5).into(),
            border: rgba(0x0f17201f).into(),
            border_strong: rgba(0x0f17203d).into(),
            text: rgb(0x0f1720).into(),
            muted: rgb(0x55636f).into(),
            link: rgb(0x0a6f80).into(),
            brand: rgb(0xb65a00).into(),
            brand_text: rgb(0x9a4b00).into(),
            brand_hover: rgb(0x9a4b00).into(),
            brand_ink: rgb(0xffffff).into(),
            brand_tint: rgba(0xb65a001c).into(),
            brand_border: rgba(0xb65a0066).into(),
            good: rgb(0x0b7a55).into(),
            warn: rgb(0x8a5300).into(),
            warn_border: rgba(0x8a530066).into(),
            bad: rgb(0xb3243a).into(),
            bad_tint: rgba(0xb3243a14).into(),
            disabled_bg: rgb(0xf1f4f7).into(),
            disabled_text: rgb(0x7c8a96).into(),
            nb_sheet: rgba(0xfbfaf5f5).into(),
            nb_paper: rgb(0xfdfcf8).into(),
            nb_border: rgba(0x8a530029).into(),
            nb_rule: rgba(0x8a53001f).into(),
            nb_ruled_line: rgba(0x8a530010).into(),
            nb_margin: rgba(0xb65a0052).into(),
            nb_tab_idle: rgba(0xf3f0e6cc).into(),
            selection: rgba(0x0a6f802b).into(),
            tab_track: rgba(0xeef2f59e).into(),
            popover_bg: rgb(0xffffff).into(),
        }
    }

    pub fn glass_shadow(&self) -> Vec<BoxShadow> {
        match self.mode {
            ThemeMode::Dark => vec![
                BoxShadow {
                    color: rgba(0x0000005c).into(),
                    offset: point(px(0.), px(14.)),
                    blur_radius: px(32.),
                    spread_radius: px(0.),
                },
                BoxShadow {
                    color: rgba(0x00000038).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(6.),
                    spread_radius: px(0.),
                },
            ],
            ThemeMode::Light => vec![
                BoxShadow {
                    color: rgba(0x0f172012).into(),
                    offset: point(px(0.), px(10.)),
                    blur_radius: px(28.),
                    spread_radius: px(0.),
                },
                BoxShadow {
                    color: rgba(0x0f17200a).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(6.),
                    spread_radius: px(0.),
                },
            ],
        }
    }

    pub fn notebook_shadow(&self) -> Vec<BoxShadow> {
        match self.mode {
            ThemeMode::Dark => vec![
                BoxShadow {
                    color: rgba(0x0000006b).into(),
                    offset: point(px(0.), px(16.)),
                    blur_radius: px(36.),
                    spread_radius: px(0.),
                },
                BoxShadow {
                    color: rgba(0x0000003d).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(8.),
                    spread_radius: px(0.),
                },
            ],
            ThemeMode::Light => vec![
                BoxShadow {
                    color: rgba(0x0f172014).into(),
                    offset: point(px(0.), px(12.)),
                    blur_radius: px(32.),
                    spread_radius: px(0.),
                },
                BoxShadow {
                    color: rgba(0x0f17200c).into(),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(3.),
                    spread_radius: px(0.),
                },
            ],
        }
    }

    pub fn popover_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: match self.mode {
                ThemeMode::Dark => rgba(0x00000080).into(),
                ThemeMode::Light => rgba(0x0f172026).into(),
            },
            offset: point(px(0.), px(10.)),
            blur_radius: px(24.),
            spread_radius: px(0.),
        }]
    }
}
