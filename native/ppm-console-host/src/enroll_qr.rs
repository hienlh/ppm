//! The enrollment link drawn as a QR code in the console, so a phone at the machine can scan it
//! instead of typing the code. Shown by `enroll-code` (and so by the installer) under the code.

use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};

/// Block-character lines drawing `link`, light modules on dark so it scans off a dark console
/// (the default of every Windows console and terminal), with the quiet zone included. `None` when
/// the text does not fit a QR code.
pub fn qr_text(link: &str) -> Option<String> {
    // Level L: the link is short and the console sharp, so the smallest code wins.
    let code = QrCode::with_error_correction_level(link.as_bytes(), EcLevel::L).ok()?;
    Some(code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_draws_as_a_square_block_of_equal_lines() {
        let text = qr_text("https://pc.example.com/?consoleHostEnrol=relay#code=7K3M9QXR2ABP").expect("fits");
        let lines: Vec<&str> = text.lines().collect();
        let width = lines[0].chars().count();
        assert!(lines.iter().all(|l| l.chars().count() == width), "every line the same width");
        // Two modules a line: a square code is about twice as wide as it is tall.
        assert!(width >= 2 * lines.len() - 2 && width <= 2 * lines.len() + 2, "{width} x {}", lines.len());
        assert!(text.chars().all(|c| matches!(c, ' ' | '█' | '▀' | '▄' | '\n')));
    }

    #[test]
    fn text_too_long_for_a_qr_code_draws_nothing() {
        assert!(qr_text(&"x".repeat(5000)).is_none());
    }
}
