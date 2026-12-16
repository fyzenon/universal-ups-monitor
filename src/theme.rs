//! Shared color palettes for the Windows and Linux GUIs.

use crate::config::AppTheme;

pub type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub dark: bool,
    pub bg: Rgb,
    pub surface: Rgb,
    pub surface_alt: Rgb,
    pub border: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub accent_pressed: Rgb,
    pub on_accent: Rgb,
    pub secondary: Rgb,
    pub secondary_hover: Rgb,
    pub secondary_pressed: Rgb,
    pub secondary_text: Rgb,
    pub field_bg: Rgb,
    pub disabled_bg: Rgb,
    pub disabled_text: Rgb,
    pub success: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
    pub danger_bg: Rgb,
    pub danger_bg_hover: Rgb,
    pub danger_bg_pressed: Rgb,
    pub on_danger: Rgb,
}

impl ThemeColors {
    pub const fn for_dark(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                bg: (32, 32, 32),
                surface: (43, 43, 43),
                surface_alt: (52, 52, 52),
                border: (69, 69, 69),
                text: (245, 245, 245),
                muted: (176, 176, 176),
                accent: (76, 194, 255),
                accent_hover: (102, 204, 255),
                accent_pressed: (58, 169, 230),
                on_accent: (11, 27, 38),
                secondary: (52, 52, 52),
                secondary_hover: (62, 62, 62),
                secondary_pressed: (74, 74, 74),
                secondary_text: (245, 245, 245),
                field_bg: (32, 32, 32),
                disabled_bg: (48, 48, 48),
                disabled_text: (138, 138, 138),
                success: (108, 203, 95),
                warning: (242, 201, 76),
                danger: (255, 138, 138),
                danger_bg: (209, 52, 56),
                danger_bg_hover: (225, 63, 68),
                danger_bg_pressed: (172, 38, 42),
                on_danger: (255, 255, 255),
            }
        } else {
            Self {
                dark: false,
                bg: (243, 243, 243),
                surface: (255, 255, 255),
                surface_alt: (247, 248, 250),
                border: (222, 225, 230),
                text: (27, 27, 27),
                muted: (95, 99, 104),
                accent: (0, 103, 192),
                accent_hover: (26, 125, 203),
                accent_pressed: (0, 90, 158),
                on_accent: (255, 255, 255),
                secondary: (240, 240, 240),
                secondary_hover: (229, 229, 229),
                secondary_pressed: (214, 214, 214),
                secondary_text: (27, 27, 27),
                field_bg: (255, 255, 255),
                disabled_bg: (237, 237, 237),
                disabled_text: (142, 142, 142),
                success: (16, 124, 16),
                warning: (157, 93, 0),
                danger: (196, 43, 28),
                danger_bg: (196, 43, 28),
                danger_bg_hover: (168, 32, 21),
                danger_bg_pressed: (142, 22, 15),
                on_danger: (255, 255, 255),
            }
        }
    }
}

/// Resolve a saved theme preference for a platform system theme.
pub fn resolve_dark(preference: AppTheme, system_dark: bool) -> bool {
    match preference {
        AppTheme::Light => false,
        AppTheme::Dark => true,
        AppTheme::System => system_dark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_have_distinct_surfaces_and_no_pure_black() {
        let light = ThemeColors::for_dark(false);
        let dark = ThemeColors::for_dark(true);
        assert!(!light.dark);
        assert!(dark.dark);
        assert_ne!(light.bg, dark.bg);
        assert_ne!(light.surface, dark.surface);
        assert_ne!(dark.bg, (0, 0, 0));
        assert_ne!(dark.surface, (0, 0, 0));
        assert_eq!(resolve_dark(AppTheme::Light, true), false);
        assert_eq!(resolve_dark(AppTheme::Dark, false), true);
        assert_eq!(resolve_dark(AppTheme::System, true), true);
        assert_eq!(resolve_dark(AppTheme::System, false), false);
    }
}
