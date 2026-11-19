//! Bounded, process-lifetime toast feedback for asynchronous results.
//!
//! Toasts are supplementary: the inline footer status stays the source of
//! truth. Nothing here is persisted — records live only for this process.

use rune::{Edge, El, Spring, SpringPair, Transition, Tx};
use rune_kit::{Kit, Toast, ToastRegion};
use std::collections::VecDeque;
use std::time::Duration;

/// Auto-dismiss window. Feedback is short-lived and tied to the result arriving.
const TOAST_TTL: Duration = Duration::from_secs(3);
const TOAST_CAPACITY: usize = 3;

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

#[derive(Default)]
pub(super) struct Host {
    pub(super) records: VecDeque<ToastRecord>,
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
        sequence
    }

    /// Dismiss expired toasts and arm the next wake. Returns true on any change.
    pub(super) fn poll(&mut self, now: Duration, tx: &mut Tx) -> bool {
        let before = self.records.len();
        self.records.retain(|record| record.deadline > now);
        if let Some(front) = self.records.front() {
            tx.wake_after(front.deadline.saturating_sub(now));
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
    for record in &state.toasts.records {
        let mut toast = Toast::new(record.key.clone(), record.title.clone());
        if let Some(description) = &record.description {
            toast = toast.description(description.clone());
        }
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
        region = region.toast(el);
    }
    Some(region.build(kit))
}
