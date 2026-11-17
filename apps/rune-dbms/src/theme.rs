//! Brand layer for the Rune workstation.
//!
//! The vendored kit palette is user-controlled (the accent is a real setting),
//! so the brand identity lives here and is applied only to chrome the user does
//! not recolor. Tokens are deliberately blue-shifted: this is an instrument
//! panel for reading tenant data, not a neutral developer shell.

use rune::Color;

pub const ABYSS: &str = "#0B1018";
pub const GRAPHITE: &str = "#151D27";
pub const RULE: &str = "#2B3745";
pub const PHOSPHOR: &str = "#E5B567";
pub const PAPER: &str = "#E9EDF3";

pub const ABYSS_LIGHT: &str = "#F5F7FA";
pub const GRAPHITE_LIGHT: &str = "#FFFFFF";
pub const RULE_LIGHT: &str = "#D3DBE6";
pub const PHOSPHOR_LIGHT: &str = "#8A5A00";
pub const PAPER_LIGHT: &str = "#11161F";

pub fn color(hex: &str) -> Color {
    rune::color::hex(hex).expect("valid brand color token")
}

pub fn scrim(dark: bool) -> Color {
    color(if dark { ABYSS } else { ABYSS_LIGHT }).alpha(0.55)
}

pub fn dark() -> Brand {
    Brand {
        base: color(ABYSS),
        surface: color(GRAPHITE),
        rule: color(RULE),
        signal: color(PHOSPHOR),
        text: color(PAPER),
    }
}

pub fn light() -> Brand {
    Brand {
        base: color(ABYSS_LIGHT),
        surface: color(GRAPHITE_LIGHT),
        rule: color(RULE_LIGHT),
        signal: color(PHOSPHOR_LIGHT),
        text: color(PAPER_LIGHT),
    }
}

pub struct Brand {
    pub base: Color,
    pub surface: Color,
    pub rule: Color,
    pub signal: Color,
    pub text: Color,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_tokens_parse_and_dark_and_light_are_distinct() {
        let dark = dark();
        let light = light();
        assert_ne!(dark.base.hex(), light.base.hex());
        assert_ne!(dark.signal.hex(), light.signal.hex());
        assert!(
            dark.base
                .hex()
                .to_lowercase()
                .starts_with(&ABYSS.to_lowercase()),
            "hex may include an alpha channel"
        );
    }

    #[test]
    fn signal_and_trace_are_not_generic_defaults() {
        assert_ne!(PHOSPHOR.to_lowercase(), "#d97757");
        assert_ne!(PHOSPHOR.to_lowercase(), "#00ff00");
        assert_ne!(ABYSS.to_lowercase(), "#0b0b0b");
    }
}
