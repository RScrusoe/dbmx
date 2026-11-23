//! Pure keyboard and pointer highlight state for palette result rows.
//!
//! Hover changes the highlighted row without requesting a scroll. Only arrow
//! key movement requests a scroll, matching the Swift palette behavior.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteHighlight {
    pub index: i64,
    pub should_scroll: bool,
}

impl Default for PaletteHighlight {
    fn default() -> Self {
        Self::new(0)
    }
}

impl PaletteHighlight {
    pub const fn new(index: i64) -> Self {
        Self {
            index,
            should_scroll: false,
        }
    }

    pub fn reset(&mut self) {
        self.index = 0;
        self.should_scroll = false;
    }

    /// Move with wraparound. The wider intermediate avoids overflow for large
    /// deltas and result counts.
    pub fn move_by(&mut self, delta: i64, count: usize) {
        if count == 0 {
            return;
        }
        let count = count as i128;
        self.index = (self.index as i128 + delta as i128).rem_euclid(count) as i64;
        self.should_scroll = true;
    }

    pub fn hover(&mut self, index: i64, count: usize) {
        if count == 0 || index < 0 || index as u128 >= count as u128 {
            return;
        }
        self.index = index;
        self.should_scroll = false;
    }

    /// Keep the highlight on a real row after the result list shrinks (for
    /// example, an async catalog refresh). Swift does this whenever its list
    /// changes; Rune clamps on the next key event with the current count.
    pub fn clamp(&mut self, count: usize) {
        self.index = if count == 0 {
            0
        } else {
            self.index
                .clamp(0, (count - 1).min(i64::MAX as usize) as i64)
        };
        self.should_scroll = false;
    }

    pub fn consume_scroll_request(&mut self) {
        self.should_scroll = false;
    }
}

#[cfg(test)]
mod tests {
    use super::PaletteHighlight;

    #[test]
    fn move_wraps_and_sets_scroll_request() {
        let mut highlight = PaletteHighlight::default();
        highlight.move_by(1, 3);
        assert_eq!(highlight.index, 1);
        assert!(highlight.should_scroll);
        highlight.move_by(-2, 3);
        assert_eq!(highlight.index, 2);
        highlight.move_by(1, 3);
        assert_eq!(highlight.index, 0);
    }

    #[test]
    fn hover_clamp_reset_and_scroll_consumption_match_swift() {
        let mut highlight = PaletteHighlight::default();
        highlight.move_by(2, 5);
        highlight.hover(4, 5);
        assert_eq!(highlight, PaletteHighlight::new(4));
        highlight.move_by(0, 5);
        highlight.clamp(2);
        assert_eq!(highlight, PaletteHighlight::new(1));
        highlight.move_by(1, 3);
        highlight.consume_scroll_request();
        assert_eq!(highlight, PaletteHighlight::new(2));
        highlight.reset();
        assert_eq!(highlight, PaletteHighlight::default());
    }

    #[test]
    fn empty_or_invalid_pointer_operations_are_safe() {
        let mut highlight = PaletteHighlight::new(2);
        highlight.move_by(i64::MAX, 0);
        highlight.hover(-1, 3);
        highlight.hover(3, 3);
        assert_eq!(highlight.index, 2);
        assert!(!highlight.should_scroll);
        highlight.clamp(0);
        assert_eq!(highlight, PaletteHighlight::default());
    }
}
