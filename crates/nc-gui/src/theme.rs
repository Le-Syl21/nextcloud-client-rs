// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The look of the window: light, dark or the system's, and the zoom.

use serde::{Deserialize, Serialize};

/// The theme the user chose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    pub fn preference(self) -> egui::ThemePreference {
        match self {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        }
    }

    /// The label key in `locales/`.
    pub fn label_key(self) -> &'static str {
        match self {
            Theme::System => "theme_system",
            Theme::Light => "theme_light",
            Theme::Dark => "theme_dark",
        }
    }
}

/// The zoom steps offered.
pub const ZOOMS: [f32; 6] = [0.8, 0.9, 1.0, 1.1, 1.25, 1.5];

/// Applies the theme and zoom to `ctx`.
pub fn apply(ctx: &egui::Context, theme: Theme, zoom: f32) {
    ctx.set_theme(theme.preference());
    ctx.set_zoom_factor(zoom.clamp(0.5, 3.0));
}
