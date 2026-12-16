//! Status icons cropped from the UUM artwork.
//!
//! Each file is 64x64 pixels in RGBA order (red, green, blue, alpha).

use crate::ui::TrayState;

pub const SIZE: usize = 64;

pub const GREEN: &[u8] = include_bytes!("../assets/status-green.rgba");
pub const YELLOW: &[u8] = include_bytes!("../assets/status-yellow.rgba");
pub const RED: &[u8] = include_bytes!("../assets/status-red.rgba");

pub fn for_tray_state(state: TrayState) -> &'static [u8] {
    match state {
        TrayState::NotConnected => RED,
        TrayState::AutoOff => YELLOW,
        TrayState::Good => GREEN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_icons_have_rgba_pixels() {
        for icon in [GREEN, YELLOW, RED] {
            assert_eq!(icon.len(), SIZE * SIZE * 4);
            assert!(icon.chunks_exact(4).any(|pixel| pixel[3] == 255));
            assert_eq!(icon[3], 0);
        }
    }

    #[test]
    fn tray_states_map_to_colored_icons() {
        let color = |icon: &[u8]| {
            let mut best = [0u8; 3];
            let mut best_alpha = 0;
            for pixel in icon.chunks_exact(4) {
                if pixel[3] > best_alpha {
                    best_alpha = pixel[3];
                    best = [pixel[0], pixel[1], pixel[2]];
                }
            }
            best
        };
        let red = color(for_tray_state(TrayState::NotConnected));
        let yellow = color(for_tray_state(TrayState::AutoOff));
        let green = color(for_tray_state(TrayState::Good));
        assert!(red[0] > red[1] && red[0] > red[2]);
        assert!(yellow[0] > 200 && yellow[1] > 180 && yellow[2] < 64);
        assert!(green[1] > green[0] && green[1] > green[2]);
    }
}
