//! Keeps a popup opened by a button press from closing on the second half of a double click.
//!
//! The opening press shows a modal, so the follow-up press of the same double click lands
//! outside it and Rune dismisses it. Rune has no guard for that any more, so openers stamp the
//! clock here and guarded modals ignore an outside dismissal inside the double click window.
use std::cell::Cell;

use rune::{El, Tx};

/// The common platform default (macOS, Windows); Rune does not expose the system value.
const DOUBLE_CLICK_INTERVAL: f64 = 0.5;

thread_local! {
    static OPENED_AT: Cell<Option<f64>> = const { Cell::new(None) };
}

/// Records that a popup is being opened by the press `tx` belongs to.
pub(crate) fn opened(tx: &Tx) {
    OPENED_AT.with(|at| at.set(Some(tx.clock())));
}

fn is_second_half_of_opening_click(now: f64) -> bool {
    OPENED_AT.with(|at| {
        at.get()
            .is_some_and(|opened| (0.0..=DOUBLE_CLICK_INTERVAL).contains(&(now - opened)))
    })
}

pub(crate) trait GuardedModal {
    /// [`El::modal`] whose dismissal ignores the double click that opened it.
    fn guarded_modal<S: 'static>(
        self,
        click_outside: bool,
        dismiss: impl Fn(&mut S) + 'static,
    ) -> Self;
}

impl GuardedModal for El {
    fn guarded_modal<S: 'static>(
        self,
        click_outside: bool,
        dismiss: impl Fn(&mut S) + 'static,
    ) -> Self {
        self.modal_tx(click_outside, move |s: &mut S, tx: &mut Tx| {
            if is_second_half_of_opening_click(tx.clock()) {
                return;
            }
            OPENED_AT.with(|at| at.set(None));
            dismiss(s);
        })
    }
}
