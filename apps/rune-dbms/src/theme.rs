//! Brand layer for the Rune workstation.
//!
//! The vendored kit palette is user-controlled (the accent is a real setting),
//! so the brand identity lives here and is applied only to chrome the user does
//! not recolor. Tokens are deliberately blue-shifted: this is an instrument
//! panel for reading tenant data, not a neutral developer shell.

use my_dbms_ffi::ProfileAccessMode;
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

/// Parse a colour string without panicking, for values that come from data.
pub fn try_color(hex: &str) -> Option<Color> {
    rune::color::hex(hex)
}

/// Neutral surfaces shared by the landing page and the workspace.
///
/// `chrome` and `sidebar` resolve to the same fill on purpose: the titlebar
/// band, the tab strip and the sidebar are one continuous frame around the
/// content, and `content` is the workspace base so landing and workspace read
/// as the same app. `raised` is the next layer up for cards and headers.
pub mod surface {
    use rune::Color;
    use rune_kit::Kit;

    pub fn chrome(kit: &Kit) -> Color {
        kit.c.layer_01
    }

    pub fn sidebar(kit: &Kit) -> Color {
        chrome(kit)
    }

    pub fn content(kit: &Kit) -> Color {
        kit.c.bg_base
    }

    pub fn raised(kit: &Kit) -> Color {
        kit.c.layer_02
    }
}

/// The one centre line every control drawn inside the 36 pt titlebar band must
/// share. Rune centres the 14 pt macOS traffic lights in the band
/// (`(36 - 14) / 2 = 11`, centre 18), so tabs, labels, close buttons and add
/// buttons centre here too instead of drifting a point above the native
/// controls. The band is symmetric around this line: its height is `2 * this`.
pub const TITLEBAR_CENTER_Y: f32 = 18.0;

/// Shared control, row, header and gap measurements.
// The token names are the public API (they mirror the design-token vocabulary),
// so lowercase is deliberate rather than an accidental global.
#[allow(non_upper_case_globals)]
pub mod size {
    pub const control_sm: f32 = 28.0;
    pub const control_md: f32 = 32.0;
    pub const row: f32 = 28.0;
    pub const header: f32 = 36.0;
    pub const gap_xs: f32 = 4.0;
    pub const gap_sm: f32 = 8.0;
    pub const gap_md: f32 = 12.0;
    pub const gap_lg: f32 = 16.0;
    /// A 2 px rule: the read-write safety hairline under the breadcrumb.
    pub const hairline: f32 = 2.0;
    /// A 1 px separator rule (tab strip, section boundaries).
    pub const divider: f32 = 1.0;
    /// Space under the tab-strip hairline before the breadcrumb. The strip is
    /// a full titlebar tall so the tabs centre on the traffic lights, 2 pt more
    /// than before, so this is `gap_sm` minus 2 to keep the toolbar in place.
    pub const titlebar_strip_bottom: f32 = 6.0;
    /// The collapsed filter chip bar: one compact row above the grid.
    pub const filter_bar: f32 = 30.0;
    /// Live/status indicator dot in a footer control.
    pub const dot: f32 = 6.0;
    /// Drag handle between two stacked panes.
    pub const splitter: f32 = 9.0;
    /// SQL editor bounds after the editor/results splitter became the real
    /// resize handle.
    pub const query_editor_min: f32 = 160.0;
    pub const query_editor_max: f32 = 620.0;
    /// Default and bounds of the resizable Explain plan pane.
    pub const query_plan_default: f32 = 180.0;
    pub const query_plan_min: f32 = 80.0;
    pub const query_plan_max: f32 = 400.0;
    /// Extra dim for a disabled footer action. Neutral buttons already paint
    /// at 0.5 when disabled, so 0.8 lands on the 40% the footer design wants.
    pub const footer_disabled_dim: f32 = 0.8;
}

/// Grid-specific measurements shared by the table adapter and its tests.
// The token names are the public API, so lowercase is deliberate.
#[allow(non_upper_case_globals)]
pub mod grid {
    /// Accent wash behind a selected row: quiet enough to read data through,
    /// strong enough to separate the row from the hover tint.
    pub const SELECTED_ALPHA: f32 = 0.14;
    /// Leading accent bar on a selected row.
    pub const SELECTED_BAR: f32 = 2.0;
}

/// Sidebar presentation limits shared by the view and the recent-table history.
pub mod sidebar {
    /// Recent tables shown before the rest of the catalog. The history keeps at
    /// least this many names per profile/database.
    pub const RECENT_LIMIT: usize = 8;
}

/// Access mode is a safety signal, not decoration. Read-write can modify tenant
/// data, so it carries the warning tone everywhere it is shown; read-only stays
/// calm. Every surface must call this so the badge and the hairline never
/// disagree.
pub fn access_mode_tone(mode: ProfileAccessMode, kit: &rune_kit::Kit) -> Color {
    match mode {
        ProfileAccessMode::ReadOnly => kit.c.info.fg,
        ProfileAccessMode::ReadWrite => kit.c.warning.fg,
    }
}

/// The four text styles the app leans on most, so views stop re-declaring them.
pub mod text {
    use rune::TextStyle;

    pub fn body() -> TextStyle {
        TextStyle::new(12.0, 430.0)
    }

    pub fn small() -> TextStyle {
        TextStyle::new(11.0, 430.0)
    }

    pub fn mono() -> TextStyle {
        TextStyle::new(11.0, 430.0).mono()
    }

    pub fn heading() -> TextStyle {
        TextStyle::new(15.0, 620.0)
    }
}

/// SQL editor syntax colours as `(light, dark)` pairs.
pub mod syntax {
    pub const KEYWORD: (&str, &str) = ("#8233a0", "#c799fa");
    pub const FUNCTION: (&str, &str) = ("#1c66a8", "#7dc2fc");
    pub const STRING: (&str, &str) = ("#217859", "#82d6ad");
    pub const NUMBER: (&str, &str) = ("#a15c0f", "#f5bf70");
}

pub fn scrim(dark: bool) -> Color {
    color(if dark { ABYSS } else { ABYSS_LIGHT }).alpha(0.55)
}

/// The app-wide `El::help` tooltip: the kit's floating surface and overlay
/// shadow, soft edges, and keycaps for shortcut chords, in place of AppKit's.
pub fn help_look(kit: &rune_kit::Kit) -> rune::HelpLook {
    rune::HelpLook::system(kit.dark)
        .fill(kit.c.surface_float)
        .ink(kit.c.text_base)
        .ring(1.0, kit.c.border_base)
        .radius(kit.radius.sm)
        .padding(8.0, 5.0)
        .font(kit.ty.caption())
        .shadows(kit.elevation.overlay.iter().copied())
        .fade(0.12, 0.08, 0.96)
        .keycaps(kit.c.layer_02, kit.c.text_muted, kit.ty.small_medium, false)
        .keycap_shape(16.0, 5.0, kit.radius.xs, 3.0, 6.0)
}

/// The text selection highlight: the kit's accent at a stronger opacity than
/// upstream's 0.3 default, so selected text stays readable on the grid and in
/// the editors.
pub fn selection(kit: &rune_kit::Kit) -> Color {
    kit.alpha(kit.c.text_accent, 0.6)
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

    #[test]
    fn chrome_and_sidebar_share_one_fill_in_both_appearances() {
        for dark in [true, false] {
            let kit = rune_theme_opencode::kit(dark);
            assert_eq!(surface::chrome(&kit), surface::sidebar(&kit));
            assert_ne!(
                surface::chrome(&kit),
                surface::content(&kit),
                "chrome must stay distinct from the content base"
            );
            assert_ne!(surface::raised(&kit), surface::content(&kit));
        }
    }

    #[test]
    fn size_scale_is_ordered_and_matches_the_documented_steps() {
        assert_eq!(size::control_sm, 28.0);
        assert_eq!(size::control_md, 32.0);
        assert_eq!(size::row, 28.0);
        assert_eq!(size::header, 36.0);
        assert!((28.0..=32.0).contains(&size::filter_bar));
        let gaps = [size::gap_xs, size::gap_sm, size::gap_md, size::gap_lg];
        assert!(gaps.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn text_scale_covers_body_small_mono_and_heading() {
        let body = text::body();
        let small = text::small();
        let heading = text::heading();
        assert!(small.size < body.size);
        assert!(body.size < heading.size);
        assert!(small.weight <= body.weight);
        assert_eq!(text::mono().size, small.size);
        assert_ne!(text::mono().family, small.family);
    }
}
