//! Bounded, process-lifetime toast feedback for asynchronous results.
//!
//! Toasts are supplementary: the inline footer status stays the source of
//! truth. Nothing here is persisted — records live only for this process.

use rune::{Edge, El, KeyEvent, Spring, SpringPair, TextEdit, Transition, Tx};
use rune_kit::{Kit, Toast, ToastRegion};
use std::collections::VecDeque;
use std::time::Duration;

/// Auto-dismiss window. Feedback is short-lived and tied to the result arriving.
const TOAST_TTL: Duration = Duration::from_secs(3);
const TOAST_CAPACITY: usize = 3;
const WAKE_FLOOR: Duration = Duration::from_millis(200);

/// Entrance spring kept under 200 ms so feedback never lingers in motion.
const TOAST_SPRING: Spring = Spring::new(0.18, 0.0);

/// Authored entrance behaviour for a toast. Reduced Motion suppresses the
/// transition entirely so feedback lands whole on the frame the result arrives.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToastMotion {
    Entrance,
    Immediate,
}

pub(super) fn motion_for(reduced_motion: bool) -> ToastMotion {
    if reduced_motion {
        ToastMotion::Immediate
    } else {
        ToastMotion::Entrance
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ToastRecord {
    pub(super) sequence: u64,
    pub(super) key: String,
    pub(super) title: String,
    pub(super) description: Option<String>,
    /// Monotonic instant at which this toast must be dismissed.
    pub(super) deadline: Duration,
}

/// Keyboard routing into the stack. Rune has no public "focus this element" API
/// at our pin; a `TextEdit` set `focused` is the supported focus request, so the
/// focused toast hosts a tiny read-only-style focus anchor named for VoiceOver.
#[derive(Default)]
pub(super) struct ToastFocus {
    pub(super) active: bool,
    /// Identity of the focused toast. An index would drift on eviction/dismiss.
    pub(super) sequence: Option<u64>,
    pub(super) origin: Option<String>,
    anchor: TextEdit,
}

pub(super) const FOCUS_ANCHOR_KEY: &str = "toast-focus-anchor";

#[derive(Default)]
pub(super) struct Host {
    pub(super) records: VecDeque<ToastRecord>,
    pub(super) focus: ToastFocus,
    sequence: u64,
}

impl Host {
    /// Enqueue a toast, evicting the oldest beyond the bound. Returns its id.
    pub(super) fn push(
        &mut self,
        title: impl Into<String>,
        description: Option<String>,
        now: Duration,
    ) -> u64 {
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        self.records.push_back(ToastRecord {
            sequence,
            key: format!("toast-{sequence}"),
            title: title.into(),
            description,
            deadline: now + TOAST_TTL,
        });
        while self.records.len() > TOAST_CAPACITY {
            self.records.pop_front();
        }
        self.reconcile_focus();
        sequence
    }

    fn focused_index(&self) -> Option<usize> {
        let sequence = self.focus.sequence?;
        self.records
            .iter()
            .position(|record| record.sequence == sequence)
    }

    fn clear_focus(&mut self) {
        self.focus.active = false;
        self.focus.sequence = None;
        self.focus.anchor.focused = false;
        self.focus.origin = None;
    }

    /// Focus belongs to a record, not a position. If that record is gone, drop
    /// focus instead of silently moving to whichever toast took its slot.
    fn reconcile_focus(&mut self) {
        if self.focus.active && self.focused_index().is_none() {
            self.clear_focus();
        }
    }

    pub(super) fn focus_within(&self, focused: Option<&str>) -> bool {
        self.focus.active && focused == Some(FOCUS_ANCHOR_KEY)
    }

    /// Move keyboard focus into the newest toast. No-op when nothing is shown.
    pub(super) fn focus_newest(&mut self, origin: Option<String>) -> bool {
        if self.records.is_empty() {
            return false;
        }
        self.focus.active = true;
        self.focus.sequence = self.records.back().map(|record| record.sequence);
        self.focus.origin = origin;
        self.focus.anchor.focused = true;
        true
    }

    /// Tab / Shift-Tab move between toasts, wrapping at the ends.
    pub(super) fn cycle(&mut self, forward: bool) -> bool {
        let Some(index) = self.focused_index() else {
            self.reconcile_focus();
            return false;
        };
        let len = self.records.len();
        let next = if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        };
        self.focus.sequence = self.records[next].sequence.into();
        self.focus.anchor.focused = true;
        true
    }

    /// Leave the stack. Removing the anchor lets `focus_return` restore the
    /// origin element; with no origin, dropping focus hands keys back to the window.
    pub(super) fn release(&mut self, tx: &mut Tx) -> bool {
        if !self.focus.active {
            return false;
        }
        self.focus.active = false;
        self.focus.sequence = None;
        self.focus.anchor.focused = false;
        if self.focus.origin.is_none() {
            tx.blur();
        }
        self.focus.origin = None;
        true
    }

    pub(super) fn dismiss(&mut self, sequence: u64) {
        self.records.retain(|record| record.sequence != sequence);
        self.reconcile_focus();
    }

    /// The window was hidden at `hidden` and shows again at `now`: every toast
    /// keeps the time it had left, as if the hidden stretch never passed.
    pub(super) fn resume_after_hidden(&mut self, hidden: Option<Duration>, now: Duration) {
        let Some(since) = hidden else {
            return;
        };
        let elapsed = now.saturating_sub(since);
        for record in &mut self.records {
            record.deadline += elapsed;
        }
    }

    /// Dismiss expired toasts and arm the next wake. A focused toast pauses its
    /// own auto-dismiss. Returns true on any change.
    pub(super) fn poll(&mut self, now: Duration, tx: &mut Tx) -> bool {
        let focused = self.focus.sequence.filter(|_| self.focus.active);
        let before = self.records.len();
        self.records
            .retain(|record| record.deadline > now || Some(record.sequence) == focused);
        self.reconcile_focus();
        // Always arm a wake. A retained, expired focused toast must be revisited
        // after focus leaves; with no wake it would never dismiss. The floor
        // keeps a paused toast from spinning the frame loop.
        if let Some(deadline) = self.records.iter().map(|record| record.deadline).min() {
            tx.wake_after(deadline.saturating_sub(now).max(WAKE_FLOOR));
        }
        self.records.len() != before
    }
}

/// Build the mounted toast region for the root overlay, when there is anything to show.
pub(super) fn view(state: &super::State, kit: &Kit, reduced_motion: bool) -> Option<El> {
    if state.toasts.records.is_empty() {
        return None;
    }
    let mut region = ToastRegion::new();
    for record in state.toasts.records.iter() {
        let mut toast = Toast::new(record.key.clone(), record.title.clone());
        if let Some(description) = &record.description {
            toast = toast.description(description.clone());
        }
        let sequence = record.sequence;
        toast = toast.on_close(move |state: &mut super::State| state.toasts.dismiss(sequence));
        let el = toast.build(kit);
        let el = match motion_for(reduced_motion) {
            ToastMotion::Immediate => el.transition(Transition::none()).motion(Spring::NONE),
            ToastMotion::Entrance => el
                .transition(
                    Transition::move_edge(Edge::Bottom)
                        .springs(SpringPair::with_exit_ratio(TOAST_SPRING, 0.75)),
                )
                .motion(TOAST_SPRING),
        };
        let el = if state.toasts.focus.sequence == Some(record.sequence) {
            let mut anchor = rune::text_input(&state.toasts.focus.anchor, kit.ty.ui_compact)
                .single_line()
                .key(FOCUS_ANCHOR_KEY)
                .label(format!("Notification: {}", record.title))
                .size(8.0, 8.0)
                .on_key(|state: &mut super::State, event: &KeyEvent, tx: &mut Tx| {
                    if event.mods.cmd || event.mods.alt || event.mods.ctrl {
                        return false;
                    }
                    match &event.key {
                        rune::Key::Tab => state.toasts.cycle(!event.mods.shift),
                        rune::Key::Escape => state.toasts.release(tx),
                        _ => false,
                    }
                });
            if let Some(origin) = state.toasts.focus.origin.as_deref() {
                anchor = anchor.focus_return(origin.to_owned());
            }
            el.child(anchor)
        } else {
            el
        };
        region = region.toast(el);
    }
    Some(region.build(kit))
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    #[test]
    fn releasing_focus_without_an_origin_blurs_the_mounted_window() {
        let mut state = crate::State::default();
        let now = crate::browse_refresh_host::monotonic_now();
        state.toasts.push("note", None, now);
        assert!(state.toasts.focus_newest(None));

        let mut runtime = Runtime::new(state, crate::view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(
            runtime.has_focus(),
            "the mounted focus anchor owns keyboard focus before release"
        );

        runtime.update(|state, tx| assert!(state.toasts.release(tx)));
        runtime.frame(1.0 / 60.0);
        assert!(
            !runtime.has_focus(),
            "with no origin, release hands keyboard focus back to the window"
        );
        assert!(!runtime.state.toasts.focus.active);
        assert!(runtime.state.toasts.focus.sequence.is_none());
        assert!(runtime.state.toasts.focus.origin.is_none());
    }
}
