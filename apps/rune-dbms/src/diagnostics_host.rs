//! Retained Rune host for the existing diagnostics model and view.
//!
//! Mount [`view`] in the destination that owns diagnostics. Keep [`HostState`]
//! in the app state for that destination's lifetime. UI callbacks only enqueue
//! effects; the owner drains one effect at a time, executes it on a worker,
//! then returns [`complete`] to the Rune thread. That single-flight contract
//! serializes recorder mutations and prevents a late Start completion from
//! overwriting a later Stop.
//!
//! Minimal integration:
//! ```ignore
//! // State { diagnostics: diagnostics_host::HostState, ... }
//! impl diagnostics_host::Host for State {
//!     fn diagnostics(&self) -> &diagnostics_host::HostState { &self.diagnostics }
//!     fn diagnostics_mut(&mut self) -> &mut diagnostics_host::HostState { &mut self.diagnostics }
//!     fn diagnostics_api(&self) -> Arc<dyn diagnostics::Api> { Arc::new(diagnostics::FfiApi(self.engine.clone().unwrap())) }
//! }
//! // In the route: diagnostics_host::view(state, cx, &kit)
//! // In the existing global key router: diagnostics_host::on_key(state, event)
//! // AppSpec.poll: s.diagnostics.request_poll(now_ms); drain one take_effect().
//! // Only wake the 250 ms poll timer while this host is visible and Capturing.
//! // CopySql: deliver_copy(&mut s.diagnostics, token, id, &sql, tx) on the Rune thread.
//! // CopyParameters: deliver_parameters_copy with the exact queued displayed text.
//! // Other effects: run_effect(api.as_ref(), effect) on a worker; complete via AppHandle,
//! // then drain the next queued effect even if complete() returned false for stale state.
//! // Route/window close: s.diagnostics.close(); capture continues and the trace is retained.
//! ```

use crate::ai_context::{self, PromptContext};
use crate::diagnostics::{self, Action, CaptureState, Model, PlanLabState, WorkerResult};
use crate::diagnostics_view::{self, Actions};
use crate::query::QueryExecutionToken;
use my_dbms_ffi::DiagnosticsSnapshotRecord;
use rune::{col, row, text, Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, Kit};
use std::collections::VecDeque;
use std::sync::Arc;

pub const POLL_INTERVAL_MS: u64 = 250;
pub const MAX_QUEUED_EFFECTS: usize = 32;
const SEARCH_TEXT_LIMIT: usize = 512;
/// The timeline renders at most this many filtered rows, so keyboard
/// navigation is bounded to the same visible window.
const CURSOR_ROW_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Start,
    Reveal,
    CopySql { event_id: u64 },
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAction {
    Start,
    Stop,
    Pause,
    Resume,
    Clear,
    Reveal,
    Hide,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Action(HostAction),
    Poll,
    CopySql { event_id: u64, sql: String },
    CopyParameters { event_id: u64, parameters: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkToken {
    pub session: u64,
    pub generation: u64,
    pub serial: u64,
}

pub enum WorkResult {
    Action(HostAction, WorkerResult),
    Poll(DiagnosticsSnapshotRecord),
}

#[derive(Clone, Debug)]
struct Queued {
    effect: Effect,
    token: WorkToken,
}

/// Persistent UI and dispatcher state. Event payloads, filters and metrics
/// remain solely in `Model`; this type adds no second diagnostics projection.
pub struct HostState {
    pub model: Model,
    pub search: TextEdit,
    pub confirmation: Option<Confirmation>,
    /// Stable identity of the keyboard-cursor event. The view's timeline rows
    /// carry matching keys so focus identity survives frame rebuilds.
    pub event_cursor: Option<u64>,
    pub visible: bool,
    session: u64,
    generation: u64,
    serial: u64,
    in_flight: Option<WorkToken>,
    in_flight_effect: Option<Effect>,
    queued: VecDeque<Queued>,
    reviewed_sql: Option<(u64, String)>,
    /// Transient feedback for an approved action that could not be performed,
    /// e.g. a reviewed SQL payload changed before approval.
    pub notice: Option<String>,
    pub last_poll_ms: Option<u64>,
    /// Query plan lab: a separate, bounded EXPLAIN projection that never
    /// touches the SQL console's controller, token, or cancellation path.
    pub plan_lab: PlanLabState,
    /// Optional because constructing the macOS log service can fail on a
    /// restricted or unsupported host. No log operation runs until requested.
    pub application_logs: Option<diagnostics_view::application_logs_host::HostState>,
    pub application_logs_error: Option<String>,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            model: Model::default(),
            search: TextEdit::new(""),
            confirmation: None,
            event_cursor: None,
            visible: false,
            session: 1,
            generation: 1,
            serial: 0,
            in_flight: None,
            in_flight_effect: None,
            queued: VecDeque::new(),
            reviewed_sql: None,
            notice: None,
            last_poll_ms: None,
            plan_lab: PlanLabState::default(),
            application_logs: None,
            application_logs_error: None,
        }
    }
}

impl HostState {
    fn token(&mut self) -> WorkToken {
        self.serial = self.serial.wrapping_add(1);
        WorkToken {
            session: self.session,
            generation: self.generation,
            serial: self.serial,
        }
    }
    fn invalidate_view(&mut self) {
        self.session = self.session.wrapping_add(1);
        // Keep already-approved recorder mutations so closing the view cannot
        // strand an accepted operation behind a stale UI session. Polls and
        // clipboard payloads are canceled at this boundary.
        self.queued
            .retain(|item| matches!(item.effect, Effect::Action(_)));
        self.confirmation = None;
        self.reviewed_sql = None;
        self.notice = None;
        self.event_cursor = None;
        self.plan_lab.invalidate();
        self.model.set_visible(false);
    }
    pub fn session(&self) -> u64 {
        self.session
    }
    pub fn open(&mut self) {
        if !self.visible {
            self.session = self.session.wrapping_add(1);
        }
        self.visible = true;
        self.model.set_visible(true);
        self.last_poll_ms = None;
        if self.application_logs.is_none() && self.application_logs_error.is_none() {
            match diagnostics_view::application_logs_host::HostState::system() {
                Ok(mut logs) => {
                    logs.open();
                    self.application_logs = Some(logs);
                }
                Err(_) => {
                    self.application_logs_error =
                        Some("macOS Unified Logging is unavailable on this system.".into());
                }
            }
        } else if let Some(logs) = self.application_logs.as_mut() {
            logs.open();
        }
    }
    /// Mirrors Swift `windowDidDisappear`: hiding stops polling and invalidates
    /// UI callbacks, while capture itself continues and the retained trace stays.
    pub fn close(&mut self) {
        self.visible = false;
        self.invalidate_view();
        if let Some(logs) = self.application_logs.as_mut() {
            logs.close();
        }
    }
    /// Queue one effect if it is not redundant and capacity allows. A dropped
    /// effect never takes a token claim, so fencing and in-flight state stay
    /// honest. Clipboard and poll work is reclaimed before a lifecycle action.
    fn push_queued(&mut self, effect: Effect, token: WorkToken) -> bool {
        let coalescable = matches!(
            effect,
            Effect::Action(HostAction::Pause | HostAction::Resume)
                | Effect::CopySql { .. }
                | Effect::CopyParameters { .. }
        );
        if coalescable && self.queued.iter().any(|item| item.effect == effect) {
            return false;
        }
        if self.queued.len() >= MAX_QUEUED_EFFECTS {
            let Some(victim) = self.queued.iter().position(|item| {
                matches!(
                    item.effect,
                    Effect::Poll | Effect::CopySql { .. } | Effect::CopyParameters { .. }
                )
            }) else {
                return false;
            };
            self.queued.remove(victim);
        }
        self.queued.push_back(Queued { effect, token });
        true
    }
    fn enqueue(&mut self, action: HostAction) {
        self.generation = self.generation.wrapping_add(1);
        self.model.loading = false;
        self.queued
            .retain(|item| !matches!(item.effect, Effect::Poll));
        let token = self.token();
        self.push_queued(Effect::Action(action), token);
    }
    pub fn take_effect(&mut self) -> Option<(WorkToken, Effect)> {
        if self.in_flight.is_some() {
            return None;
        }
        let next = self.queued.pop_front()?;
        self.in_flight = Some(next.token);
        self.in_flight_effect = Some(next.effect.clone());
        Some((next.token, next.effect))
    }
    /// Return a taken worker effect to the front of the queue when its async
    /// Rune owner is not available yet. Keep the work queued without claiming
    /// it is running; a later owner drain can safely start it.
    pub fn restore_effect(&mut self, token: WorkToken, effect: Effect) -> bool {
        if self.in_flight != Some(token) || self.in_flight_effect.as_ref() != Some(&effect) {
            return false;
        }
        self.in_flight = None;
        self.in_flight_effect = None;
        self.queued.push_front(Queued { effect, token });
        true
    }
    pub fn should_poll_at(&self, now_ms: u64) -> bool {
        self.visible
            && self.model.state == CaptureState::Capturing
            && self.in_flight.is_none()
            && self.queued.is_empty()
            && self
                .last_poll_ms
                .map_or(true, |last| now_ms.saturating_sub(last) >= POLL_INTERVAL_MS)
    }
    pub fn request_poll(&mut self, now_ms: u64) -> bool {
        if !self.should_poll_at(now_ms) {
            return false;
        }
        let Some(generation) = self.model.begin_poll() else {
            return false;
        };
        self.last_poll_ms = Some(now_ms);
        let token = self.token();
        // generation is also checked by Model::apply. Host generation binds
        // this poll to the current lifecycle session.
        let _ = generation;
        self.push_queued(Effect::Poll, token)
    }
    fn begin_confirmation(&mut self, request: Confirmation) {
        self.notice = None;
        if let Confirmation::CopySql { event_id } = request {
            self.reviewed_sql = self
                .model
                .events
                .iter()
                .find(|e| e.id == event_id)
                .map(|e| (event_id, e.sql.clone()));
            if self.reviewed_sql.is_none() {
                return;
            }
        } else {
            self.reviewed_sql = None;
        }
        self.confirmation = Some(request);
    }
    /// Request a Rune confirmation from another owner callback. This only
    /// changes modal state; it never queues an engine or clipboard effect.
    #[cfg(test)]
    pub fn request_confirmation(&mut self, request: Confirmation) {
        if self.visible {
            self.begin_confirmation(request);
        }
    }
    fn confirm(&mut self) {
        let Some(request) = self.confirmation.take() else {
            return;
        };
        match request {
            Confirmation::Start => self.enqueue(HostAction::Start),
            Confirmation::Reveal => self.enqueue(HostAction::Reveal),
            Confirmation::Clear => self.enqueue(HostAction::Clear),
            Confirmation::CopySql { event_id } => {
                let reviewed = self.reviewed_sql.take();
                let current = self.model.events.iter().find(|e| e.id == event_id);
                if let (Some((reviewed_id, sql)), Some(current)) = (reviewed, current) {
                    if reviewed_id == event_id && current.sql == sql {
                        // Clipboard delivery is a queued effect consumed through
                        // the Rune-thread Tx by the host adapter.
                        let token = self.token();
                        self.push_queued(Effect::CopySql { event_id, sql }, token);
                    } else {
                        self.notice = Some(
                            "The event changed before the copy was confirmed; nothing was copied. Review it and try again."
                                .into(),
                        );
                    }
                } else {
                    self.notice = Some(
                        "The reviewed event is no longer in the trace; nothing was copied.".into(),
                    );
                }
            }
        }
    }
    fn cancel(&mut self) {
        self.confirmation = None;
        self.reviewed_sql = None;
        self.notice = None;
    }
    fn synchronize_filter(&mut self) {
        // The search editor accepts arbitrary text; the filter mirror stays
        // bounded so matching a pasted wall of text cannot stall a frame.
        self.model.filter.text = self.search.text.chars().take(SEARCH_TEXT_LIMIT).collect();
    }
    /// Filtered events in the order the timeline renders them (newest first),
    /// capped to the same visible window as the view.
    fn visible_event_ids(&self) -> Vec<u64> {
        self.model
            .filtered()
            .into_iter()
            .rev()
            .take(CURSOR_ROW_LIMIT)
            .map(|event| event.id)
            .collect()
    }
    /// A filter can hide the selected/cursored event. Drop both identities so a
    /// later copy or detail action can never target a row the user cannot see.
    fn revalidate_selection(&mut self) {
        let visible = self.visible_event_ids();
        if self.model.selected.is_some_and(|id| !visible.contains(&id)) {
            self.model.select(None);
        }
        if self.event_cursor.is_some_and(|id| !visible.contains(&id)) {
            self.event_cursor = None;
        }
    }
}

pub trait Host: 'static {
    fn diagnostics(&self) -> &HostState;
    fn diagnostics_mut(&mut self) -> &mut HostState;
    fn diagnostics_api(&self) -> Arc<dyn diagnostics::Api>;
    /// Dispatch one EXPLAIN / EXPLAIN ANALYZE for the current browse view on
    /// the dedicated plan-lab path. The host must never route this through the
    /// SQL console controller or its cancellation token. Default keeps test
    /// hosts inert.
    fn diagnostics_plan_lab_explain(
        &mut self,
        _analyze: bool,
        _generation: u64,
        _token: QueryExecutionToken,
    ) {
    }
    fn application_logs(&self) -> Option<&diagnostics_view::application_logs_host::HostState> {
        self.diagnostics().application_logs.as_ref()
    }
    fn application_logs_mut(
        &mut self,
    ) -> Option<&mut diagnostics_view::application_logs_host::HostState> {
        self.diagnostics_mut().application_logs.as_mut()
    }
    fn application_logs_unavailable_error(&self) -> Option<&str> {
        self.diagnostics().application_logs_error.as_deref()
    }
    /// Optional shortcut integration point; host uses Cmd-Shift-P/K routing.
    fn diagnostics_intent(&mut self, _intent: ShortcutIntent) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutIntent {
    TogglePause,
    RequestClearConfirmation,
    ToggleFailures,
    ToggleSlow,
    ShowAllOperations,
}

pub fn view<H: Host>(host: &H, cx: &mut Cx<H>, kit: &Kit) -> El {
    let application_logs = diagnostics_view::application_logs_host::view(host, cx, kit);
    let state = host.diagnostics();
    let mut root = diagnostics_view::view(
        &state.model,
        &state.search,
        kit,
        Actions {
            start_after_warning: Some(start::<H>),
            stop: Some(stop::<H>),
            pause: Some(pause::<H>),
            resume: Some(resume::<H>),
            clear_after_confirmation: Some(clear::<H>),
            reveal_after_confirmation: Some(reveal::<H>),
            hide: Some(hide::<H>),
            copy_sql_after_confirmation: Some(copy_sql::<H>),
            copy_parameters: Some(copy_parameters::<H>),
            select: Some(select::<H>),
            search_edit: Some(search_edit::<H>),
            search_changed: Some(search_changed::<H>),
            toggle_failures: Some(toggle_failures::<H>),
            toggle_slow: Some(toggle_slow::<H>),
            reset_filters: Some(reset_filters::<H>),
            set_operation: Some(set_operation::<H>),
            plan_lab_explain: Some(plan_lab_explain::<H>),
            plan_lab_analyze: Some(plan_lab_analyze::<H>),
            plan_lab_cancel: Some(plan_lab_cancel::<H>),
            plan_lab_toggle_raw: Some(plan_lab_toggle_raw::<H>),
            plan_lab_copy_prompt: Some(plan_lab_copy_prompt::<H>),
        },
        application_logs,
        &state.plan_lab,
    );
    let _ = cx;
    if let Some(which) = state.confirmation {
        let dialog = confirmation_view::<H>(
            which,
            state.reviewed_sql.as_ref().map(|(_, sql)| sql.as_str()),
            kit,
        )
        .key("diagnostics-confirmation-dialog")
        .w(470.0)
        .max_w(560.0)
        .padding(22.0)
        .radius(12.0)
        .border(1.0, kit.c.border_muted)
        .fill(kit.c.layer_01)
        .shadow(18.0, 36.0, kit.c.scrim.alpha(0.45))
        .modal(false, cancel::<H>);
        root = rune::el()
            .key("diagnostics-host-root")
            .w_full()
            .h_full()
            .child(root)
            .child(
                rune::el()
                    .key("diagnostics-confirmation-scrim")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(crate::theme::scrim(kit.dark))
                    .a11y_hidden(),
            )
            .child(
                rune::el()
                    .key("diagnostics-confirmation-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .padding(20.0)
                    .center()
                    .child(dialog),
            );
    }
    if let Some(notice) = state.notice.as_deref() {
        root = root.child(
            rune::el()
                .key("diagnostics-notice-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(20.0)
                .justify_end()
                .child(
                    rune::el()
                        .key("diagnostics-copy-notice-card")
                        .center()
                        .padding(10.0)
                        .radius(6.0)
                        .fill(kit.c.layer_01)
                        .border(1.0, kit.c.border_muted)
                        .child(
                            text(notice)
                                .key("diagnostics-copy-notice")
                                .font(kit.ty.small)
                                .color(kit.c.warning.fg),
                        ),
                ),
        );
    }
    root
}

fn confirmation_view<H: Host>(which: Confirmation, reviewed_sql: Option<&str>, k: &Kit) -> El {
    let (title, body, confirm) = match which {
        Confirmation::Start => (
            diagnostics_view::CAPTURE_WARNING_TITLE,
            diagnostics_view::CAPTURE_WARNING,
            "Start Capture",
        ),
        Confirmation::Reveal => (
            diagnostics_view::REVEAL_WARNING_TITLE,
            diagnostics_view::REVEAL_WARNING,
            "Reveal for This Session",
        ),
        Confirmation::CopySql { .. } => (
            diagnostics_view::RAW_SQL_WARNING_TITLE,
            diagnostics_view::RAW_SQL_WARNING,
            "Copy Raw SQL",
        ),
        Confirmation::Clear => (
            diagnostics_view::CLEAR_WARNING_TITLE,
            diagnostics_view::CLEAR_WARNING,
            "Clear Trace",
        ),
    };
    let mut content = col()
        .w_full()
        .gap(16.0)
        .child(
            text(title)
                .font(TextStyle::new(19.0, 650.0))
                .color(k.c.text_base),
        )
        .child(
            text(body)
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        );
    if matches!(which, Confirmation::CopySql { .. }) {
        content = content.child(
            col()
                .w_full()
                .max_h(240.0)
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .padding(10.0)
                .border(1.0, k.c.border_muted)
                .radius(6.0)
                .fill(k.c.layer_02)
                .child(
                    text(reviewed_sql.unwrap_or("This event is no longer available."))
                        .font(TextStyle::new(12.0, 400.0))
                        .color(k.c.text_base)
                        .wrap_anywhere(),
                ),
        );
    }
    content.child(
        row()
            .w_full()
            .justify_end()
            .gap(8.0)
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Neutral)
                    .on_press(cancel::<H>)
                    .build(k)
                    .key("diagnostics-confirm-cancel"),
            )
            .child(
                Button::new(confirm)
                    .variant(if which == Confirmation::Clear {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Submit
                    })
                    .on_press(approve::<H>)
                    .build(k)
                    .key("diagnostics-confirm-approve"),
            ),
    )
}

/// Route diagnostics keys from the owning AppSpec key callback. Confirmation-
/// sensitive shortcuts only request UI confirmations; navigation keys move a
/// bounded cursor through the filtered timeline.
pub fn on_key<H: Host>(host: &mut H, event: &KeyEvent) -> bool {
    let state = host.diagnostics();
    if !state.visible || state.confirmation.is_some() {
        return false;
    }
    // The search field owns every chord while focused, including Cmd-Shift
    // shortcuts; otherwise typing a letter could toggle a filter behind it.
    if host.diagnostics().search.focused {
        return false;
    }
    if handle_shortcut(host, event) {
        return true;
    }
    handle_navigation(host, event)
}

fn handle_shortcut<H: Host>(host: &mut H, event: &KeyEvent) -> bool {
    if !event.mods.cmd || !event.mods.shift {
        return false;
    }
    let key = match &event.key {
        Key::Text(s) => s.to_ascii_lowercase(),
        Key::Command(c) => c.to_ascii_lowercase().to_string(),
        _ => return false,
    };
    let intent = match key.as_str() {
        "p" => ShortcutIntent::TogglePause,
        "k" => ShortcutIntent::RequestClearConfirmation,
        "f" => ShortcutIntent::ToggleFailures,
        "s" => ShortcutIntent::ToggleSlow,
        "a" => ShortcutIntent::ShowAllOperations,
        _ => return false,
    };
    match intent {
        ShortcutIntent::TogglePause => match host.diagnostics().model.state {
            CaptureState::Capturing => pause::<H>(host),
            CaptureState::Paused => resume::<H>(host),
            CaptureState::Off => start::<H>(host),
        },
        ShortcutIntent::RequestClearConfirmation => clear::<H>(host),
        ShortcutIntent::ToggleFailures => toggle_failures::<H>(host),
        ShortcutIntent::ToggleSlow => toggle_slow::<H>(host),
        ShortcutIntent::ShowAllOperations => set_operation::<H>(host, String::new()),
    }
    host.diagnostics_intent(intent);
    true
}

fn handle_navigation<H: Host>(host: &mut H, event: &KeyEvent) -> bool {
    if event.is_command('c') && event.mods.cmd && !event.mods.shift {
        if host.diagnostics().model.selected.is_none() {
            return false;
        }
        copy_sql::<H>(host);
        return true;
    }
    if event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.shift {
        return false;
    }
    match &event.key {
        Key::Up => move_cursor::<H>(host, false),
        Key::Down => move_cursor::<H>(host, true),
        Key::Enter => open_detail::<H>(host),
        Key::Text(s) => match s.to_ascii_lowercase().as_str() {
            "k" => move_cursor::<H>(host, false),
            "j" => move_cursor::<H>(host, true),
            _ => false,
        },
        _ => false,
    }
}

/// Move the keyboard cursor one row through the visible filtered timeline.
/// `forward` walks toward the bottom of the list (Down/J).
fn move_cursor<H: Host>(host: &mut H, forward: bool) -> bool {
    let ids = host.diagnostics().visible_event_ids();
    if ids.is_empty() {
        return false;
    }
    let state = host.diagnostics();
    let current = state
        .event_cursor
        .and_then(|id| ids.iter().position(|candidate| *candidate == id))
        .or_else(|| {
            state
                .model
                .selected
                .and_then(|id| ids.iter().position(|candidate| *candidate == id))
        });
    let index = match current {
        Some(index) if forward => (index + 1).min(ids.len() - 1),
        Some(index) => index.saturating_sub(1),
        None if forward => 0,
        None => ids.len() - 1,
    };
    let id = ids[index];
    let state = host.diagnostics_mut();
    state.event_cursor = Some(id);
    state.model.select(Some(id));
    true
}

/// Enter commits the cursor to the detail pane. Selection follows the cursor
/// while navigating, so this is the accessible "open detail" action.
fn open_detail<H: Host>(host: &mut H) -> bool {
    let state = host.diagnostics();
    let Some(id) = state.event_cursor.or(state.model.selected) else {
        return false;
    };
    if !state.visible_event_ids().contains(&id) {
        return false;
    }
    host.diagnostics_mut().model.select(Some(id));
    true
}

fn start<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().begin_confirmation(Confirmation::Start);
}
fn clear<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().begin_confirmation(Confirmation::Clear);
}
fn reveal<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().begin_confirmation(Confirmation::Reveal);
}
fn copy_sql<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    let id = h.diagnostics().model.selected;
    if let Some(event_id) = id {
        h.diagnostics_mut()
            .begin_confirmation(Confirmation::CopySql { event_id });
    }
}
fn copy_parameters<H: Host>(h: &mut H, event_id: u64) {
    let state = h.diagnostics_mut();
    if !state.visible {
        return;
    }
    let Some(event) = state.model.events.iter().find(|event| event.id == event_id) else {
        return;
    };
    // Swift copies the displayed parameter text, including the redacted summary.
    let parameters = state.model.parameter_text(event);
    let token = state.token();
    state.push_queued(
        Effect::CopyParameters {
            event_id,
            parameters,
        },
        token,
    );
}
fn stop<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    let d = h.diagnostics_mut();
    d.confirmation = None;
    d.reviewed_sql = None;
    // Match Swift Stop: clear the retained local trace immediately, then
    // disable capture off-thread; disabling is the engine recorder's privacy boundary.
    d.model.stop();
    d.enqueue(HostAction::Stop);
}
fn pause<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().enqueue(HostAction::Pause);
}
fn resume<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().enqueue(HostAction::Resume);
}
fn hide<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().enqueue(HostAction::Hide);
}
fn select<H: Host>(h: &mut H, id: u64) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().model.select(Some(id));
}
fn search_edit<H: Host>(h: &mut H) -> &mut TextEdit {
    &mut h.diagnostics_mut().search
}
fn search_changed<H: Host>(h: &mut H, _tx: &mut Tx) {
    if !h.diagnostics().visible {
        return;
    }
    let state = h.diagnostics_mut();
    state.synchronize_filter();
    state.revalidate_selection();
}
fn toggle_failures<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    let state = h.diagnostics_mut();
    state.model.filter.failures_only = !state.model.filter.failures_only;
    state.revalidate_selection();
}
fn toggle_slow<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    let state = h.diagnostics_mut();
    state.model.filter.slow_only = !state.model.filter.slow_only;
    state.revalidate_selection();
}
fn reset_filters<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    let state = h.diagnostics_mut();
    state.model.filter = diagnostics::Filter::default();
    state.search = TextEdit::new("");
    state.revalidate_selection();
}
fn set_operation<H: Host>(h: &mut H, value: String) {
    if !h.diagnostics().visible {
        return;
    }
    let state = h.diagnostics_mut();
    state.model.filter.operation = (!value.is_empty()).then_some(value);
    state.revalidate_selection();
}
fn arm_plan_lab<H: Host>(h: &mut H, analyze: bool) -> Option<(u64, QueryExecutionToken)> {
    if !h.diagnostics().visible || h.diagnostics().plan_lab.cancel_pending {
        return None;
    }
    let context = h.diagnostics().plan_lab.context.clone()?;
    let session = h.diagnostics().session();
    let armed = h
        .diagnostics_mut()
        .plan_lab
        .begin(context, session, analyze);
    Some(armed)
}
fn plan_lab_explain<H: Host>(h: &mut H) {
    if let Some((generation, token)) = arm_plan_lab::<H>(h, false) {
        h.diagnostics_plan_lab_explain(false, generation, token);
    }
}
fn plan_lab_analyze<H: Host>(h: &mut H) {
    if let Some((generation, token)) = arm_plan_lab::<H>(h, true) {
        h.diagnostics_plan_lab_explain(true, generation, token);
    }
}
fn plan_lab_cancel<H: Host>(h: &mut H) {
    if h.diagnostics().visible {
        h.diagnostics_mut().plan_lab.cancel();
    }
}
fn plan_lab_toggle_raw<H: Host>(h: &mut H) {
    if h.diagnostics().visible {
        let lab = &mut h.diagnostics_mut().plan_lab;
        lab.raw_expanded = !lab.raw_expanded;
    }
}
fn plan_lab_copy_prompt<H: Host>(h: &mut H, tx: &mut Tx) {
    if !h.diagnostics().visible {
        return;
    }
    let Some(result) = h.diagnostics().plan_lab.result.as_ref() else {
        return;
    };
    let mode = if result.analyze {
        "EXPLAIN ANALYZE · execution metrics"
    } else {
        "EXPLAIN · optimizer estimates"
    };
    let mut details = vec![
        ("table", result.table.clone()),
        ("database", result.database.clone()),
        ("engine", result.engine.clone()),
        ("plan summary", result.summary.headline.clone()),
        (
            "plan evidence",
            if result.raw.is_some() {
                "Bounded projection of parsed plan operators and metrics"
            } else {
                "Parsed plan operators are unavailable"
            }
            .into(),
        ),
    ];
    if result.plan_truncated {
        details.push(("coverage", "Engine truncated this plan".into()));
    }
    if let Some(note) = &result.summary.estimate_vs_actual {
        details.push(("estimate vs actual", note.clone()));
    }
    let prompt = ai_context::build_plan_prompt(&PromptContext {
        title: "Query plan review",
        sql: Some(&result.sql),
        mode: Some(mode),
        details,
        raw: result.raw.as_deref(),
        ask: ai_context::PLAN_REVIEW_ASK,
    });
    tx.copy(prompt);
}
fn cancel<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().cancel();
}
fn approve<H: Host>(h: &mut H) {
    if !h.diagnostics().visible {
        return;
    }
    h.diagnostics_mut().confirm();
}

/// Worker-only operation body. The host must call this for no more than one
/// token at a time, and only launch the next effect after completion returns.
pub fn run_effect(api: &dyn diagnostics::Api, effect: Effect) -> Option<WorkResult> {
    match effect {
        Effect::Poll => Some(WorkResult::Poll(
            api.snapshot(diagnostics::EVENT_LIMIT as u32),
        )),
        Effect::CopySql { .. } | Effect::CopyParameters { .. } => None,
        Effect::Action(action) => {
            match action {
                HostAction::Start | HostAction::Resume => api.set_enabled(true),
                HostAction::Pause => {
                    let snapshot = api.snapshot(diagnostics::EVENT_LIMIT as u32);
                    api.set_enabled(false);
                    return Some(WorkResult::Action(
                        action,
                        WorkerResult::PausedSnapshot(snapshot),
                    ));
                }
                HostAction::Stop => {
                    api.set_enabled(false);
                }
                HostAction::Clear => api.clear(),
                _ => {}
            }
            Some(WorkResult::Action(action, WorkerResult::Done))
        }
    }
}

/// Rune-thread completion trampoline. Poll and clipboard results require the
/// original visible session; approved actions may settle across a hide while
/// generation and queued lifecycle intents fence stale capture state changes.
pub fn complete(state: &mut HostState, token: WorkToken, result: WorkResult) -> bool {
    if state.in_flight != Some(token) {
        return false;
    }
    state.in_flight = None;
    let expected = state.in_flight_effect.take();
    let matches_effect = match (expected.as_ref(), &result) {
        (Some(Effect::Poll), WorkResult::Poll(_)) => true,
        (Some(Effect::Action(expected)), WorkResult::Action(actual, _)) => expected == actual,
        _ => false,
    };
    if !matches_effect {
        return false;
    }
    match result {
        WorkResult::Poll(snapshot) => {
            if token.session != state.session || token.generation != state.generation {
                return false;
            }
            let generation = state.model.generation;
            state.model.apply(generation, snapshot);
            true
        }
        WorkResult::Action(host_action, result) => {
            let newer_transition = state.queued.iter().any(|item| {
                item.token.serial > token.serial
                    && matches!(
                        item.effect,
                        Effect::Action(
                            HostAction::Start
                                | HostAction::Stop
                                | HostAction::Pause
                                | HostAction::Resume
                        )
                    )
            });
            let generation_current = token.generation == state.generation;
            let apply_transition = generation_current || !newer_transition;
            let action = match host_action {
                HostAction::Start => Action::StartAfterWarning,
                HostAction::Stop => Action::Stop,
                HostAction::Pause => Action::Pause,
                HostAction::Resume => Action::Resume,
                HostAction::Clear => Action::ClearAfterConfirmation,
                HostAction::Reveal => Action::RevealAfterConfirmation,
                HostAction::Hide => Action::Hide,
            };
            if let WorkerResult::PausedSnapshot(snapshot) = result {
                retain_pause_snapshot(&mut state.model, snapshot);
            }
            let apply_action = apply_transition
                || match host_action {
                    HostAction::Clear | HostAction::Hide => true,
                    HostAction::Reveal => !state.queued.iter().any(|item| {
                        matches!(
                            item.effect,
                            Effect::Action(HostAction::Clear | HostAction::Stop)
                        )
                    }),
                    HostAction::Start
                    | HostAction::Stop
                    | HostAction::Pause
                    | HostAction::Resume => false,
                };
            if apply_action {
                diagnostics::apply_local(&mut state.model, action);
            }
            generation_current
        }
    }
}

fn retain_pause_snapshot(model: &mut Model, snapshot: DiagnosticsSnapshotRecord) {
    if model.state != CaptureState::Capturing {
        return;
    }
    let was_visible = model.visible;
    model.visible = true;
    let generation = model.generation;
    model.apply(generation, snapshot);
    model.visible = was_visible;
}

/// Consume a queued CopySql effect on the Rune thread. The caller then passes
/// the returned bytes to `Tx::copy`; no worker or dialog callback sees the
/// clipboard directly. `complete_copy` releases the single-flight token.
pub fn confirmed_sql_for_effect(
    state: &HostState,
    token: WorkToken,
    event_id: u64,
    reviewed: &str,
) -> Option<String> {
    if token.session != state.session || token.generation != state.generation {
        return None;
    }
    match state.in_flight_effect.as_ref()? {
        Effect::CopySql {
            event_id: queued_id,
            sql,
        } if state.in_flight == Some(token) && *queued_id == event_id && sql == reviewed => {}
        _ => return None,
    }
    state
        .model
        .events
        .iter()
        .find(|e| e.id == event_id && e.sql == reviewed)
        .map(|e| e.sql.clone())
}
pub fn complete_copy(state: &mut HostState, token: WorkToken) -> bool {
    if state.in_flight != Some(token) {
        return false;
    }
    state.in_flight = None;
    let is_copy = matches!(
        state.in_flight_effect.take(),
        Some(Effect::CopySql { .. } | Effect::CopyParameters { .. })
    );
    if !is_copy {
        return false;
    }
    token.session == state.session && token.generation == state.generation
}

pub fn confirmed_parameters_for_effect(
    state: &HostState,
    token: WorkToken,
    event_id: u64,
    reviewed: &str,
) -> Option<String> {
    if token.session != state.session || token.generation != state.generation {
        return None;
    }
    match state.in_flight_effect.as_ref()? {
        Effect::CopyParameters {
            event_id: queued_id,
            parameters,
        } if state.in_flight == Some(token) && *queued_id == event_id && parameters == reviewed => {
        }
        _ => return None,
    }
    state
        .model
        .events
        .iter()
        .find(|event| event.id == event_id)
        .map(|event| state.model.parameter_text(event))
        .filter(|current| current == reviewed)
}

pub fn deliver_parameters_copy(
    state: &mut HostState,
    token: WorkToken,
    event_id: u64,
    reviewed: &str,
    tx: &mut Tx,
) -> bool {
    let Some(parameters) = confirmed_parameters_for_effect(state, token, event_id, reviewed) else {
        let _ = complete_copy(state, token);
        return false;
    };
    tx.copy(parameters);
    complete_copy(state, token)
}

/// Convenience for the owning host's app-thread effect drain.
pub fn deliver_copy(
    state: &mut HostState,
    token: WorkToken,
    event_id: u64,
    reviewed: &str,
    tx: &mut Tx,
) -> bool {
    let Some(sql) = confirmed_sql_for_effect(state, token, event_id, reviewed) else {
        let _ = complete_copy(state, token);
        return false;
    };
    tx.copy(sql);
    complete_copy(state, token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    #[test]
    fn plan_lab_actions_arm_cancel_and_toggle_on_the_dedicated_path() {
        use crate::diagnostics::PlanLabContext;
        let mut host = RuntimeHost {
            state: HostState::default(),
            api: Arc::new(FakeApi::default()),
        };
        host.state.open();
        host.state.plan_lab.context = Some(PlanLabContext {
            database: "tenant".into(),
            table: "orders".into(),
            ..Default::default()
        });
        plan_lab_explain::<RuntimeHost>(&mut host);
        assert_eq!(
            host.state.plan_lab.phase,
            crate::diagnostics::PlanLabPhase::Running
        );
        assert!(!host.state.plan_lab.running_analyze);
        let first_generation = host.state.plan_lab.generation;

        plan_lab_analyze::<RuntimeHost>(&mut host);
        assert!(host.state.plan_lab.running_analyze);
        assert_ne!(host.state.plan_lab.generation, first_generation);

        plan_lab_toggle_raw::<RuntimeHost>(&mut host);
        assert!(host.state.plan_lab.raw_expanded);

        plan_lab_cancel::<RuntimeHost>(&mut host);
        assert_eq!(
            host.state.plan_lab.phase,
            crate::diagnostics::PlanLabPhase::Idle
        );
        assert!(host.state.plan_lab.cancel_pending);

        // A second Explain cannot start a concurrent query while the cancelled
        // worker has not reported that it returned.
        let generation_after_cancel = host.state.plan_lab.generation;
        plan_lab_explain::<RuntimeHost>(&mut host);
        assert_eq!(host.state.plan_lab.generation, generation_after_cancel);
        assert_eq!(
            host.state.plan_lab.phase,
            crate::diagnostics::PlanLabPhase::Idle
        );
    }

    #[test]
    fn lifecycle_dispatch_is_single_flight_and_stale_work_is_rejected() {
        let mut h = HostState::default();
        h.open();
        h.model.start();
        assert!(h.request_poll(0));
        let (poll, effect) = h.take_effect().unwrap();
        assert_eq!(effect, Effect::Poll);
        h.enqueue(HostAction::Stop);
        assert!(h.take_effect().is_none());
        assert!(!complete(&mut h, poll, WorkResult::Poll(empty())));
        let (stop, effect) = h.take_effect().unwrap();
        assert_eq!(effect, Effect::Action(HostAction::Stop));
        assert!(complete(
            &mut h,
            stop,
            WorkResult::Action(HostAction::Stop, WorkerResult::Done)
        ));
        assert_eq!(h.model.state, CaptureState::Off);
        assert!(h.model.events.is_empty());
    }
    #[test]
    fn cancellation_and_sql_confirmation_are_payload_bound() {
        let mut h = HostState::default();
        h.open();
        h.model.events.push(crate::diagnostics::Event {
            id: 7,
            timestamp_ms: 0,
            operation: "query".into(),
            database: None,
            table: None,
            sql: "SELECT 1".into(),
            parameters: vec![],
            outcome: "Success".into(),
            duration_us: 1,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        });
        h.model.select(Some(7));
        h.begin_confirmation(Confirmation::CopySql { event_id: 7 });
        h.cancel();
        assert_eq!(h.confirmation, None);
        assert!(h.queued.is_empty());
        h.begin_confirmation(Confirmation::CopySql { event_id: 7 });
        h.confirm();
        let (token, effect) = h.take_effect().unwrap();
        assert!(matches!(effect, Effect::CopySql { event_id: 7, .. }));
        assert_eq!(
            confirmed_sql_for_effect(&h, token, 7, "SELECT 1").as_deref(),
            Some("SELECT 1")
        );
        assert!(confirmed_sql_for_effect(&h, token, 8, "SELECT 1").is_none());
        assert!(run_effect(&FakeApi::default(), effect).is_none());
        h.model.events[0].sql = "SELECT 2".into();
        assert!(confirmed_sql_for_effect(&h, token, 7, "SELECT 1").is_none());
    }

    #[test]
    fn approval_only_queues_start_reveal_and_clear_effects() {
        for (confirmation, expected) in [
            (Confirmation::Start, HostAction::Start),
            (Confirmation::Reveal, HostAction::Reveal),
            (Confirmation::Clear, HostAction::Clear),
        ] {
            let mut h = HostState::default();
            h.open();
            h.request_confirmation(confirmation);
            assert_eq!(h.confirmation, Some(confirmation));
            assert!(h.queued.is_empty());
            h.confirm();
            assert_eq!(h.take_effect().unwrap().1, Effect::Action(expected));
        }
    }

    #[test]
    fn effect_queue_is_bounded_and_coalesces_repeated_requests() {
        let mut h = HostState::default();
        h.open();
        for _ in 0..80 {
            h.enqueue(HostAction::Pause);
        }
        assert_eq!(h.queued.len(), 1, "identical pause requests coalesce");
        for _ in 0..80 {
            h.enqueue(HostAction::Resume);
        }
        assert_eq!(
            h.queued.len(),
            2,
            "the queued pause and resume are both retained once"
        );

        for id in 0..80u64 {
            let token = h.token();
            h.push_queued(
                Effect::CopyParameters {
                    event_id: id,
                    parameters: "displayed".into(),
                },
                token,
            );
        }
        assert_eq!(h.queued.len(), MAX_QUEUED_EFFECTS);
        assert!(
            h.queued
                .iter()
                .any(|item| item.effect == Effect::Action(HostAction::Pause)),
            "a lifecycle action is never the victim of the cap"
        );

        // An identical clipboard request while saturated adds no work and no
        // token claim; unique in-flight serials remain fenced.
        let before = h.queued.len();
        let survivor = h.queued.back().unwrap().effect.clone();
        let token = h.token();
        assert!(!h.push_queued(survivor.clone(), token));
        assert_eq!(h.queued.len(), before);
        let mut serials: Vec<u64> = h.queued.iter().map(|item| item.token.serial).collect();
        serials.sort_unstable();
        serials.dedup();
        assert_eq!(serials.len(), before);

        assert_eq!(
            h.take_effect().unwrap().1,
            Effect::Action(HostAction::Pause)
        );
        assert!(h.queued.len() < MAX_QUEUED_EFFECTS);
    }

    #[test]
    fn search_mirror_is_bounded_to_512_chars_without_changing_normal_input() {
        let mut h = HostState::default();
        h.open();
        h.search = TextEdit::new("SELECT");
        h.synchronize_filter();
        assert_eq!(h.model.filter.text, "SELECT");

        let long = "λ".repeat(SEARCH_TEXT_LIMIT + 40);
        h.search = TextEdit::new(&long);
        h.synchronize_filter();
        assert_eq!(h.model.filter.text.chars().count(), SEARCH_TEXT_LIMIT);
        assert!(h.model.filter.text.chars().all(|c| c == 'λ'));
    }

    fn key_event(key: Key, cmd: bool, shift: bool) -> KeyEvent {
        let mut mods = KeyEvent {
            key: key.clone(),
            mods: Default::default(),
        }
        .mods;
        mods.cmd = cmd;
        mods.shift = shift;
        KeyEvent { key, mods }
    }

    struct KeyHost {
        state: HostState,
        api: Arc<FakeApi>,
    }
    impl Host for KeyHost {
        fn diagnostics(&self) -> &HostState {
            &self.state
        }
        fn diagnostics_mut(&mut self) -> &mut HostState {
            &mut self.state
        }
        fn diagnostics_api(&self) -> Arc<dyn diagnostics::Api> {
            self.api.clone()
        }
    }
    fn key_host() -> KeyHost {
        let mut state = HostState::default();
        state.open();
        KeyHost {
            state,
            api: Arc::new(FakeApi::default()),
        }
    }

    #[test]
    fn keyboard_cursor_walks_the_filtered_timeline_in_visible_order() {
        let mut h = key_host();
        for id in 1..=4u64 {
            let mut event = synthetic_event(id);
            event.outcome = if id % 2 == 0 {
                "Failure".into()
            } else {
                "Success".into()
            };
            h.state.model.events.push(event);
        }
        let down = || key_event(Key::Down, false, false);
        let up = || key_event(Key::Up, false, false);

        // The view renders newest first: 4, 3, 2, 1.
        assert!(on_key(&mut h, &down()));
        assert_eq!(h.state.model.selected, Some(4));
        assert_eq!(h.state.event_cursor, Some(4));
        assert!(on_key(&mut h, &down()));
        assert_eq!(h.state.model.selected, Some(3));
        assert!(on_key(&mut h, &up()));
        assert_eq!(h.state.model.selected, Some(4));
        assert!(on_key(
            &mut h,
            &key_event(Key::Text("j".into()), false, false)
        ));
        assert_eq!(h.state.model.selected, Some(3));
        assert!(on_key(
            &mut h,
            &key_event(Key::Text("k".into()), false, false)
        ));
        assert_eq!(h.state.model.selected, Some(4));
        assert!(on_key(&mut h, &key_event(Key::Enter, false, false)));
        assert_eq!(h.state.model.selected, Some(4));
        assert!(on_key(&mut h, &up()), "selection clamps at the newest row");
        assert_eq!(h.state.model.selected, Some(4));

        // Cmd-Shift-F narrows to failures 4 and 2; the cursor reconciles.
        assert!(on_key(
            &mut h,
            &key_event(Key::Text("f".into()), true, true)
        ));
        assert!(h.state.model.filter.failures_only);
        assert!(on_key(&mut h, &down()));
        assert_eq!(h.state.model.selected, Some(2));
        assert!(
            on_key(&mut h, &down()),
            "selection clamps at the oldest row"
        );
        assert_eq!(h.state.model.selected, Some(2));
    }

    #[test]
    fn filter_changes_clear_a_now_hidden_selection_and_cursor() {
        let mut h = key_host();
        for id in 1..=4u64 {
            let mut event = synthetic_event(id);
            event.outcome = if id == 2 {
                "Failure".into()
            } else {
                "Success".into()
            };
            h.state.model.events.push(event);
        }
        h.state.model.select(Some(1));
        h.state.event_cursor = Some(1);

        assert!(on_key(
            &mut h,
            &key_event(Key::Text("f".into()), true, true)
        ));
        assert!(h.state.model.filter.failures_only);
        assert_eq!(
            h.state.model.selected, None,
            "a hidden event must not remain the copy target"
        );
        assert_eq!(h.state.event_cursor, None);
        assert!(!on_key(&mut h, &key_event(Key::Command('c'), true, false)));
        assert_eq!(h.state.confirmation, None);

        // A selection that still matches the new filter is left alone.
        toggle_failures::<KeyHost>(&mut h);
        h.state.model.select(Some(2));
        set_operation::<KeyHost>(&mut h, "query".into());
        assert_eq!(h.state.model.selected, Some(2));
    }

    #[test]
    fn copy_confirmation_mismatch_reports_why_nothing_was_copied() {
        let mut h = HostState::default();
        h.open();
        h.model.events.push(synthetic_event(7));
        h.model.select(Some(7));
        h.begin_confirmation(Confirmation::CopySql { event_id: 7 });

        // A poll mutates the reviewed payload before approval.
        h.model.events[0].sql = "SELECT 2".into();
        h.confirm();
        assert_eq!(h.confirmation, None);
        assert!(h.queued.is_empty(), "no clipboard work for a stale review");
        assert!(
            h.notice.as_deref().is_some_and(|n| n.contains("changed")),
            "the user must see that the copy did not happen: {:?}",
            h.notice
        );

        // A matching review re-enables the copy and clears the old feedback.
        h.model.events[0].sql = "SELECT 1".into();
        h.begin_confirmation(Confirmation::CopySql { event_id: 7 });
        assert_eq!(h.notice, None);
        h.confirm();
        assert_eq!(
            h.take_effect().unwrap().1,
            Effect::CopySql {
                event_id: 7,
                sql: "SELECT 1".into()
            }
        );
    }

    #[test]
    fn copy_notice_is_rendered_as_explicit_feedback() {
        use rune::{Env, Runtime};
        let mut state = HostState::default();
        state.open();
        state.notice = Some("Nothing was copied".into());
        let mut rt = Runtime::new(
            RuntimeHost {
                state,
                api: Arc::new(FakeApi::default()),
            },
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(1.0);
        assert!(rt.elements().iter().any(|e| {
            e.key.as_deref() == Some("diagnostics-copy-notice")
                && e.text.as_deref() == Some("Nothing was copied")
        }));
    }

    #[test]
    fn keyboard_copy_uses_the_existing_sql_confirmation_gate() {
        let mut h = key_host();
        h.state.model.events.push(synthetic_event(7));
        h.state.model.select(Some(7));
        let cmd_c = key_event(Key::Command('c'), true, false);
        assert!(on_key(&mut h, &cmd_c));
        assert_eq!(
            h.state.confirmation,
            Some(Confirmation::CopySql { event_id: 7 })
        );
        assert!(
            h.state.queued.is_empty(),
            "no clipboard work before approval"
        );
        h.state.model.select(None);
        h.state.cancel();
        assert!(!on_key(&mut h, &cmd_c));
    }

    #[test]
    fn presented_confirmation_and_text_focus_own_the_keyboard() {
        let mut h = key_host();
        h.state.model.events.push(synthetic_event(1));
        h.state.begin_confirmation(Confirmation::Start);
        assert!(!on_key(
            &mut h,
            &key_event(Key::Text("k".into()), true, true)
        ));
        assert_eq!(h.state.confirmation, Some(Confirmation::Start));
        assert!(!on_key(&mut h, &key_event(Key::Down, false, false)));
        assert_eq!(h.state.model.selected, None);

        h.state.cancel();
        h.state.search.focused = true;
        assert!(!on_key(&mut h, &key_event(Key::Down, false, false)));
        assert_eq!(h.state.model.selected, None);
    }

    #[test]
    fn diagnostics_search_focus_blocks_every_global_shortcut() {
        let mut h = key_host();
        h.state.search.focused = true;
        for key in ["p", "k", "f", "s", "a"] {
            assert!(
                !on_key(&mut h, &key_event(Key::Text(key.into()), true, true)),
                "Cmd-Shift-{key} must not dispatch while the search field owns focus"
            );
        }
        assert!(h.state.queued.is_empty());
        assert_eq!(h.state.confirmation, None);
        assert!(!h.state.model.filter.failures_only);
        assert!(!h.state.model.filter.slow_only);
        assert!(h.state.model.filter.operation.is_none());
        assert!(!on_key(&mut h, &key_event(Key::Down, false, false)));
    }

    #[test]
    fn filter_toggles_are_reachable_from_the_keyboard() {
        let mut h = key_host();
        assert!(on_key(
            &mut h,
            &key_event(Key::Text("s".into()), true, true)
        ));
        assert!(h.state.model.filter.slow_only);
        assert!(on_key(
            &mut h,
            &key_event(Key::Text("s".into()), true, true)
        ));
        assert!(!h.state.model.filter.slow_only);
        h.state.model.filter.operation = Some("query".into());
        assert!(on_key(
            &mut h,
            &key_event(Key::Text("a".into()), true, true)
        ));
        assert_eq!(h.state.model.filter.operation, None);
    }

    #[test]
    fn timeline_rows_have_stable_keys_and_accessible_roles() {
        use rune::{Env, Runtime};
        let mut host = render_host();
        host.state.model.events.push(synthetic_event(11));
        host.state.model.events.push(synthetic_event(12));
        host.state.model.select(Some(12));
        let mut rt = Runtime::new(host, runtime_view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(1.0);
        let elements = rt.elements();
        for id in [11u64, 12] {
            let key = format!("diag-event-{id}");
            assert!(
                elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some(key.as_str())),
                "missing stable timeline key {key}"
            );
        }
        assert!(elements.iter().any(|e| {
            e.role == "listbox" && e.label.as_deref() == Some("Diagnostics event timeline")
        }));
        assert!(elements.iter().any(|e| {
            e.role == "option"
                && e.key.as_deref() == Some("diag-event-12")
                && e.label.as_deref() == Some("Event 12: query Success")
        }));
    }

    #[derive(Default)]
    struct FakeApi(Mutex<Vec<&'static str>>);
    impl diagnostics::Api for FakeApi {
        fn set_enabled(&self, enabled: bool) {
            self.0
                .lock()
                .unwrap()
                .push(if enabled { "enable" } else { "disable" });
        }
        fn snapshot(&self, _: u32) -> DiagnosticsSnapshotRecord {
            self.0.lock().unwrap().push("snapshot");
            empty()
        }
        fn clear(&self) {
            self.0.lock().unwrap().push("clear");
        }
    }

    #[test]
    fn fake_worker_serializes_poll_and_stop_recorder_calls() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        h.open();
        h.model.start();
        assert!(h.request_poll(0));
        let (poll_token, Effect::Poll) = h.take_effect().unwrap() else {
            panic!("poll expected")
        };
        h.enqueue(HostAction::Stop);
        assert!(h.take_effect().is_none(), "no overlapping poll/action work");
        let poll_result = run_effect(&api, Effect::Poll).unwrap();
        assert!(!complete(&mut h, poll_token, poll_result));
        let (stop_token, effect) = h.take_effect().unwrap();
        let stop_result = run_effect(&api, effect).unwrap();
        assert!(complete(&mut h, stop_token, stop_result));
        assert_eq!(*api.0.lock().unwrap(), ["snapshot", "disable"]);
        assert_eq!(h.model.state, CaptureState::Off);
    }

    #[test]
    fn polling_is_visible_capture_only_and_limited_to_one_per_interval() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        assert!(!h.request_poll(0));
        h.open();
        h.model.start();
        assert!(h.request_poll(0));
        let (token, effect) = h.take_effect().unwrap();
        assert!(!h.request_poll(250), "an in-flight poll must never overlap");
        assert!(complete(&mut h, token, run_effect(&api, effect).unwrap()));
        assert!(!h.request_poll(249));
        assert!(h.request_poll(250));
        h.close();
        assert!(!h.request_poll(1_000));
        assert_eq!(*api.0.lock().unwrap(), ["snapshot"]);
    }

    #[test]
    fn stale_pause_snapshot_is_retained_before_a_later_clear() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        h.open();
        h.model.start();
        h.model.events.push(synthetic_event(91));
        h.enqueue(HostAction::Pause);
        let (pause_token, pause_effect) = h.take_effect().unwrap();
        h.enqueue(HostAction::Clear);
        assert!(!complete(
            &mut h,
            pause_token,
            run_effect(&api, pause_effect).unwrap()
        ));
        assert_eq!(h.model.state, CaptureState::Paused);
        assert_eq!(h.model.events.len(), 1, "pause keeps the final local trace");
        let (clear_token, clear_effect) = h.take_effect().unwrap();
        assert!(complete(
            &mut h,
            clear_token,
            run_effect(&api, clear_effect).unwrap()
        ));
        assert!(h.model.events.is_empty());
        assert_eq!(h.model.state, CaptureState::Paused);
        assert_eq!(*api.0.lock().unwrap(), ["snapshot", "disable", "clear"]);
    }

    #[test]
    fn pause_worker_takes_final_snapshot_before_disabling() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        h.open();
        h.model.start();
        h.enqueue(HostAction::Pause);
        let (token, effect) = h.take_effect().unwrap();
        let result = run_effect(&api, effect).unwrap();
        assert!(matches!(
            result,
            WorkResult::Action(HostAction::Pause, WorkerResult::PausedSnapshot(_))
        ));
        assert_eq!(*api.0.lock().unwrap(), ["snapshot", "disable"]);
        assert!(complete(&mut h, token, result));
        assert_eq!(h.model.state, CaptureState::Paused);
    }

    #[test]
    fn closing_invalidates_polling_but_retains_capture_and_approved_actions() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        h.open();
        h.model.start();
        h.model.events.push(synthetic_event(12));
        h.enqueue(HostAction::Pause);
        h.close();
        assert!(!h.visible);
        assert_eq!(h.model.state, CaptureState::Capturing);
        assert_eq!(h.model.events.len(), 1);
        assert!(!h.request_poll(10_000));
        let (token, effect) = h.take_effect().unwrap();
        assert_eq!(effect, Effect::Action(HostAction::Pause));
        assert!(complete(&mut h, token, run_effect(&api, effect).unwrap()));
        assert_eq!(h.model.state, CaptureState::Paused);
        assert_eq!(
            h.model.events.len(),
            1,
            "final pause snapshot is retained after close"
        );
        assert_eq!(*api.0.lock().unwrap(), ["snapshot", "disable"]);
    }

    #[test]
    fn a_late_start_cannot_override_a_newer_stop_intent() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        h.open();
        h.enqueue(HostAction::Start);
        let (start_token, start_effect) = h.take_effect().unwrap();
        h.enqueue(HostAction::Stop);
        let start_result = run_effect(&api, start_effect).unwrap();
        assert!(!complete(&mut h, start_token, start_result));
        let (stop_token, stop_effect) = h.take_effect().unwrap();
        assert!(complete(
            &mut h,
            stop_token,
            run_effect(&api, stop_effect).unwrap()
        ));
        assert_eq!(*api.0.lock().unwrap(), ["enable", "disable"]);
        assert_eq!(h.model.state, CaptureState::Off);
    }

    #[test]
    fn close_reopen_keeps_accepted_pause_start_order_and_polling_bounded() {
        let api = FakeApi::default();
        let mut h = HostState::default();
        h.open();
        h.enqueue(HostAction::Pause);
        let (pause, effect) = h.take_effect().unwrap();
        h.close();
        h.open();
        h.enqueue(HostAction::Start);
        assert!(!h.request_poll(10_000));
        assert!(!complete(&mut h, pause, run_effect(&api, effect).unwrap()));
        let (start, effect) = h.take_effect().unwrap();
        assert!(complete(&mut h, start, run_effect(&api, effect).unwrap()));
        assert_eq!(h.model.state, CaptureState::Capturing);
        assert!(h.request_poll(10_000));
        let (poll, poll_effect) = h.take_effect().unwrap();
        assert!(!h.request_poll(10_001));
        h.enqueue(HostAction::Stop);
        assert!(!complete(
            &mut h,
            start,
            WorkResult::Action(HostAction::Start, WorkerResult::Done)
        ));
        assert!(!complete(
            &mut h,
            poll,
            run_effect(&api, poll_effect).unwrap()
        ));
        let (stop, effect) = h.take_effect().unwrap();
        assert!(complete(&mut h, stop, run_effect(&api, effect).unwrap()));
        assert_eq!(h.model.state, CaptureState::Off);
    }

    struct RuntimeHost {
        state: HostState,
        api: Arc<FakeApi>,
    }
    impl Host for RuntimeHost {
        fn diagnostics(&self) -> &HostState {
            &self.state
        }
        fn diagnostics_mut(&mut self) -> &mut HostState {
            &mut self.state
        }
        fn diagnostics_api(&self) -> Arc<dyn diagnostics::Api> {
            self.api.clone()
        }
    }
    fn runtime_view(host: &RuntimeHost, cx: &mut Cx<RuntimeHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        view(host, cx, &kit)
    }

    struct FakeLogService;
    impl diagnostics_view::application_logs_host::SnapshotService for FakeLogService {
        fn create(
            &self,
        ) -> Result<std::path::PathBuf, diagnostics_view::application_logs::ApplicationLogError>
        {
            Ok(std::path::PathBuf::from("/fake/snapshot.log"))
        }
        fn open(
            &self,
            _snapshot: &std::path::Path,
            _application: Option<&std::path::Path>,
        ) -> Result<(), diagnostics_view::application_logs::ApplicationLogError> {
            Ok(())
        }
        fn reveal_folder(
            &self,
        ) -> Result<(), diagnostics_view::application_logs::ApplicationLogError> {
            Ok(())
        }
    }

    fn render_host() -> RuntimeHost {
        let mut state = HostState::default();
        state.open();
        state.application_logs = Some(diagnostics_view::application_logs_host::HostState::new(
            Arc::new(FakeLogService),
        ));
        RuntimeHost {
            state,
            api: Arc::new(FakeApi::default()),
        }
    }

    #[test]
    fn mounted_diagnostics_log_menu_renders_in_synthetic_png_and_tree() {
        for (width, height) in [(900, 620), (1280, 800)] {
            let temp = std::env::temp_dir().join(format!(
                "mydbms-diagnostics-host-{}-{width}x{height}",
                std::process::id()
            ));
            std::fs::create_dir_all(&temp).unwrap();
            let png = temp.join("diagnostics.png");
            let tree = temp.join("diagnostics.json");
            let args = rune::tooling::Args::parse_from(
                [
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = rune::AppSpec::new(
                "MyDBMS Diagnostics",
                (width as f32, height as f32),
                render_host,
                runtime_view,
            );
            rune::tooling::headless(rune::App::new(spec), args);
            assert!(std::fs::metadata(png).unwrap().len() > 1_000);
            let tree = std::fs::read_to_string(tree).unwrap();
            assert!(tree.contains("application-logs-menu"));
            assert!(tree.contains("Open Logs…"));

            let mut runtime = rune::Runtime::new(
                render_host(),
                runtime_view,
                (width as f32, height as f32),
                rune::Env::new(true, 1.0),
            );
            runtime.frame(1.0 / 60.0);
            click_key(&mut runtime, "application-logs-menu");
            assert_eq!(
                runtime
                    .popup_menu()
                    .and_then(|menu| menu.find("default"))
                    .map(rune::PopupItem::title),
                Some("Open in Default App")
            );
            runtime.resolve_popup(Some("default")).unwrap();
            let logs = runtime
                .state
                .state
                .application_logs
                .as_mut()
                .expect("fake log service is retained by Diagnostics");
            let (token, effect) = logs.take_effect().expect("menu queues fake work");
            let result = diagnostics_view::application_logs_host::run_effect(
                logs.service().as_ref(),
                effect,
            );
            assert!(diagnostics_view::application_logs_host::complete(
                logs, token, result
            ));
        }
    }

    #[test]
    fn mounted_diagnostics_plan_lab_explains_missing_context() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut rt = Runtime::new(render_host(), runtime_view, size, Env::new(true, 1.0));
            rt.frame(1.0);
            let elements = rt.elements();
            assert!(
                elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some("plan-lab-section")),
                "the plan lab section must be mounted even without a table page"
            );
            assert!(elements.iter().any(|e| {
                e.key.as_deref() == Some("plan-lab-no-context")
                    && e.text.as_deref() == Some("Load a table page to enable Explain")
            }));
            assert!(rt.state.state.plan_lab.context.is_none());
        }
    }

    fn click_key(rt: &mut rune::Runtime<RuntimeHost>, key: &str) {
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing runtime element {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn runtime_parameter_copy_matches_display_and_rejects_changed_payload() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = HostState::default();
            state.open();
            let mut event = synthetic_event(91);
            event.parameters = vec!["synthetic-value".into()];
            state.model.events.push(event);
            state.model.select(Some(91));
            let mut rt = rune::Runtime::new(
                RuntimeHost {
                    state,
                    api: Arc::new(FakeApi::default()),
                },
                runtime_view,
                size,
                rune::Env::new(true, 1.0),
            );
            rt.frame(1.0);
            // The plan lab section keeps its geometry even without a browse
            // context, so scroll the scrollable detail pane to the action row.
            rt.wheel_xy(size.0 - 180.0, size.1 / 2.0, 0.0, -300.0);
            rt.frame(1.0 / 60.0);
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some("Copy Parameters"))
                .expect("copy button label")
                .rect;
            let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            rt.pointer_down(point.0, point.1);
            rt.pointer_up(point.0, point.1);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.state.confirmation.is_none());
            let (token, effect) = rt.state.state.take_effect().expect("button queues copy");
            let Effect::CopyParameters {
                event_id,
                parameters,
            } = effect
            else {
                panic!("wrong copy effect")
            };
            assert_eq!(parameters, "1 bound parameter(s)");
            assert_eq!(
                confirmed_parameters_for_effect(&rt.state.state, token, event_id, &parameters),
                Some(parameters.clone())
            );
            rt.state.state.model.reveal_parameters = true;
            assert!(
                confirmed_parameters_for_effect(&rt.state.state, token, event_id, &parameters)
                    .is_none()
            );
            assert!(complete_copy(&mut rt.state.state, token));
            copy_parameters(&mut rt.state, 91);
            let (token, effect) = rt.state.state.take_effect().unwrap();
            let Effect::CopyParameters {
                event_id,
                parameters,
            } = effect
            else {
                panic!("wrong copy effect")
            };
            assert_eq!(parameters, "1: synthetic-value");
            assert_eq!(
                confirmed_parameters_for_effect(&rt.state.state, token, event_id, &parameters),
                Some(parameters.clone())
            );
            rt.state.state.close();
            assert!(
                confirmed_parameters_for_effect(&rt.state.state, token, event_id, &parameters)
                    .is_none()
            );
            complete_copy(&mut rt.state.state, token);
        }
    }

    #[test]
    fn rune_runtime_confirmation_layouts_at_compact_and_wide_sizes() {
        use rune::{Env, Runtime};
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = HostState::default();
            state.open();
            state.model.events.push(crate::diagnostics::Event {
                id: 77,
                timestamp_ms: 1_800_000_000_000,
                operation: "Query rows".into(),
                database: Some("tenant_alpha".into()),
                table: Some("invoices".into()),
                sql: "SELECT id, total FROM invoices WHERE customer_id = ?".into(),
                parameters: vec!["customer-9182".into()],
                outcome: "Success".into(),
                duration_us: 683_000,
                rows: Some(1),
                columns: Some(2),
                bytes: Some(16),
                error: None,
                cache: Some("Miss".into()),
                explorer_reused: Some(true),
            });
            state.model.select(Some(77));
            state.begin_confirmation(Confirmation::Start);
            let mut rt = Runtime::new(
                RuntimeHost {
                    state,
                    api: Arc::new(FakeApi::default()),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            rt.frame(1.0);
            let controls = rt.elements();
            assert!(controls
                .iter()
                .any(|e| e.key.as_deref() == Some("diagnostics-confirmation-dialog")));
            assert!(controls
                .iter()
                .any(|e| e.key.as_deref() == Some("diagnostics-confirm-approve")));
            assert!(controls
                .iter()
                .any(|e| e.text.as_deref() == Some("Capture can include sensitive SQL")));
            let artifact = std::env::temp_dir().join(format!(
                "diagnostics-confirmation-{}x{}.tree.txt",
                size.0 as u32, size.1 as u32
            ));
            std::fs::write(&artifact, format!("viewport={size:?}\n{controls:#?}")).unwrap();
            let cancel = controls
                .iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-confirm-cancel"))
                .unwrap()
                .rect;
            let p = (cancel[0] + cancel[2] / 2.0, cancel[1] + cancel[3] / 2.0);
            rt.pointer_down(p.0, p.1);
            rt.pointer_up(p.0, p.1);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.state.confirmation, None);
            assert!(
                rt.state.state.queued.is_empty(),
                "cancel must not enable capture"
            );
            rt.frame(1.0);
            assert!(rt.elements().iter().any(|e| {
                e.text
                    .as_deref()
                    .is_some_and(|s| s.contains("SELECT id, total FROM invoices"))
            }));
            let mut approve_state = HostState::default();
            approve_state.open();
            approve_state.begin_confirmation(Confirmation::Start);
            let approve_api = Arc::new(FakeApi::default());
            let mut approve_rt = Runtime::new(
                RuntimeHost {
                    state: approve_state,
                    api: approve_api.clone(),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            approve_rt.frame(1.0);
            let approve = approve_rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-confirm-approve"))
                .unwrap()
                .rect;
            let p = (approve[0] + approve[2] / 2.0, approve[1] + approve[3] / 2.0);
            approve_rt.pointer_down(p.0, p.1);
            approve_rt.pointer_up(p.0, p.1);
            approve_rt.frame(1.0 / 60.0);
            assert_eq!(approve_rt.state.state.confirmation, None);
            assert_eq!(
                approve_rt.state.state.queued.front().map(|x| &x.effect),
                Some(&Effect::Action(HostAction::Start))
            );
            assert!(approve_api.0.lock().unwrap().is_empty());

            let mut sql_state = HostState::default();
            sql_state.open();
            sql_state.model.events.push(synthetic_event(77));
            sql_state.model.select(Some(77));
            sql_state.request_confirmation(Confirmation::CopySql { event_id: 77 });
            let sql_api = Arc::new(FakeApi::default());
            let mut sql_rt = Runtime::new(
                RuntimeHost {
                    state: sql_state,
                    api: sql_api.clone(),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            sql_rt.frame(1.0);
            let sql_controls = sql_rt.elements();
            assert!(sql_controls
                .iter()
                .any(|e| e.text.as_deref() == Some("Copy raw SQL?")));
            assert!(sql_controls
                .iter()
                .any(|e| e.text.as_deref() == Some("SELECT 1")));
            let cancel = sql_controls
                .iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-confirm-cancel"))
                .unwrap()
                .rect;
            let p = (cancel[0] + cancel[2] / 2.0, cancel[1] + cancel[3] / 2.0);
            sql_rt.pointer_down(p.0, p.1);
            sql_rt.pointer_up(p.0, p.1);
            sql_rt.frame(1.0 / 60.0);
            assert!(sql_rt.state.state.queued.is_empty());
            assert!(sql_api.0.lock().unwrap().is_empty());

            let mut sql_approve_state = HostState::default();
            sql_approve_state.open();
            sql_approve_state.model.events.push(synthetic_event(77));
            sql_approve_state.model.select(Some(77));
            sql_approve_state.request_confirmation(Confirmation::CopySql { event_id: 77 });
            let sql_approve_api = Arc::new(FakeApi::default());
            let mut sql_approve_rt = Runtime::new(
                RuntimeHost {
                    state: sql_approve_state,
                    api: sql_approve_api.clone(),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            sql_approve_rt.frame(1.0);
            click_key(&mut sql_approve_rt, "diagnostics-confirm-approve");
            assert!(matches!(
                sql_approve_rt.state.state.queued.front().map(|item| &item.effect),
                Some(Effect::CopySql {
                    event_id: 77,
                    sql
                }) if sql == "SELECT 1"
            ));
            assert!(sql_approve_api.0.lock().unwrap().is_empty());

            let mut reveal_state = HostState::default();
            reveal_state.open();
            reveal_state.model.events.push(synthetic_event(78));
            reveal_state.model.select(Some(78));
            reveal_state.request_confirmation(Confirmation::Reveal);
            let reveal_api = Arc::new(FakeApi::default());
            let mut reveal_rt = Runtime::new(
                RuntimeHost {
                    state: reveal_state,
                    api: reveal_api.clone(),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            reveal_rt.frame(1.0);
            let reveal_controls = reveal_rt.elements();
            assert!(reveal_controls
                .iter()
                .any(|e| e.text.as_deref() == Some("Reveal parameter values?")));
            let cancel = reveal_controls
                .iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-confirm-cancel"))
                .unwrap()
                .rect;
            let p = (cancel[0] + cancel[2] / 2.0, cancel[1] + cancel[3] / 2.0);
            reveal_rt.pointer_down(p.0, p.1);
            reveal_rt.pointer_up(p.0, p.1);
            reveal_rt.frame(1.0 / 60.0);
            assert!(reveal_rt.state.state.queued.is_empty());
            assert!(reveal_api.0.lock().unwrap().is_empty());

            let mut reveal_approve_state = HostState::default();
            reveal_approve_state.open();
            let mut event = synthetic_event(79);
            event.parameters.push("synthetic-sensitive-value".into());
            reveal_approve_state.model.events.push(event);
            reveal_approve_state.request_confirmation(Confirmation::Reveal);
            let reveal_approve_api = Arc::new(FakeApi::default());
            let mut reveal_approve_rt = Runtime::new(
                RuntimeHost {
                    state: reveal_approve_state,
                    api: reveal_approve_api.clone(),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            reveal_approve_rt.frame(1.0);
            click_key(&mut reveal_approve_rt, "diagnostics-confirm-approve");
            assert_eq!(
                reveal_approve_rt
                    .state
                    .state
                    .queued
                    .front()
                    .map(|item| &item.effect),
                Some(&Effect::Action(HostAction::Reveal))
            );
            assert!(reveal_approve_api.0.lock().unwrap().is_empty());

            let mut clear_approve_state = HostState::default();
            clear_approve_state.open();
            clear_approve_state.model.events.push(synthetic_event(80));
            clear_approve_state.request_confirmation(Confirmation::Clear);
            let clear_approve_api = Arc::new(FakeApi::default());
            let mut clear_approve_rt = Runtime::new(
                RuntimeHost {
                    state: clear_approve_state,
                    api: clear_approve_api.clone(),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            clear_approve_rt.frame(1.0);
            click_key(&mut clear_approve_rt, "diagnostics-confirm-approve");
            assert_eq!(
                clear_approve_rt
                    .state
                    .state
                    .queued
                    .front()
                    .map(|item| &item.effect),
                Some(&Effect::Action(HostAction::Clear))
            );
            assert!(clear_approve_api.0.lock().unwrap().is_empty());

            let search_info = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-search"))
                .unwrap();
            let search = search_info.rect;
            let p = (search[0] + search[2] / 2.0, search[1] + search[3] / 2.0);
            rt.pointer_down(p.0, p.1);
            rt.pointer_up(p.0, p.1);
            rt.frame(1.0 / 60.0);
            for ch in "SELECT".chars() {
                rt.key(rune::KeyEvent {
                    key: rune::Key::Text(ch.to_string()),
                    mods: Default::default(),
                });
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rt.state.state.search.text, "SELECT");
            assert_eq!(rt.state.state.model.filter.text, "SELECT");

            let mut shortcut_state = HostState::default();
            shortcut_state.open();
            let mut shortcut_rt = Runtime::new(
                RuntimeHost {
                    state: shortcut_state,
                    api: Arc::new(FakeApi::default()),
                },
                runtime_view,
                size,
                Env::new(true, 1.0),
            );
            shortcut_rt.on_key = Some(|host, event, _tx| on_key(host, event));
            shortcut_rt.frame(1.0);
            let mut p_shortcut = rune::KeyEvent {
                key: rune::Key::Command('p'),
                mods: Default::default(),
            };
            p_shortcut.mods.cmd = true;
            p_shortcut.mods.shift = true;
            shortcut_rt.key(p_shortcut);
            shortcut_rt.frame(1.0 / 60.0);
            assert_eq!(
                shortcut_rt.state.state.confirmation,
                Some(Confirmation::Start)
            );
            let mut k_shortcut = rune::KeyEvent {
                key: rune::Key::Command('k'),
                mods: Default::default(),
            };
            k_shortcut.mods.cmd = true;
            k_shortcut.mods.shift = true;
            shortcut_rt.key(k_shortcut.clone());
            shortcut_rt.frame(1.0 / 60.0);
            assert_eq!(
                shortcut_rt.state.state.confirmation,
                Some(Confirmation::Start),
                "a presented confirmation wins over Cmd-Shift-K"
            );
            assert!(shortcut_rt.state.state.queued.is_empty());
            let cancel = shortcut_rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-confirm-cancel"))
                .unwrap()
                .rect;
            let p = (cancel[0] + cancel[2] / 2.0, cancel[1] + cancel[3] / 2.0);
            shortcut_rt.pointer_down(p.0, p.1);
            shortcut_rt.pointer_up(p.0, p.1);
            shortcut_rt.frame(1.0 / 60.0);
            assert_eq!(shortcut_rt.state.state.confirmation, None);
            assert!(shortcut_rt.state.state.queued.is_empty());

            // Once nothing is presented, Cmd-Shift-K still requests Clear.
            shortcut_rt.key(k_shortcut);
            shortcut_rt.frame(1.0 / 60.0);
            assert_eq!(
                shortcut_rt.state.state.confirmation,
                Some(Confirmation::Clear)
            );
            let cancel = shortcut_rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("diagnostics-confirm-cancel"))
                .unwrap()
                .rect;
            let p = (cancel[0] + cancel[2] / 2.0, cancel[1] + cancel[3] / 2.0);
            shortcut_rt.pointer_down(p.0, p.1);
            shortcut_rt.pointer_up(p.0, p.1);
            shortcut_rt.frame(1.0 / 60.0);
            assert_eq!(shortcut_rt.state.state.confirmation, None);
            let artifact = std::env::temp_dir().join(format!(
                "diagnostics-selected-{}x{}.tree.txt",
                size.0 as u32, size.1 as u32
            ));
            std::fs::write(
                &artifact,
                format!("viewport={size:?}\n{:#?}", rt.elements()),
            )
            .unwrap();
        }
    }
    fn empty() -> DiagnosticsSnapshotRecord {
        use my_dbms_ffi::DiagnosticsStatsRecord as S;
        DiagnosticsSnapshotRecord {
            events: vec![],
            stats: S {
                enabled: false,
                event_count: 0,
                retained_bytes: 0,
                recorded_events: 0,
                evicted_events: 0,
                oversize_dropped_events: 0,
                contention_dropped_events: 0,
                dropped_events: 0,
                statement_count: 0,
                success_count: 0,
                error_count: 0,
                timeout_count: 0,
                total_duration_us: 0,
                minimum_duration_us: None,
                maximum_duration_us: None,
                average_duration_us: None,
                p50_duration_us: None,
                p95_duration_us: None,
                rows_returned: 0,
                columns_returned: 0,
                bytes_returned: None,
                cache_hits: 0,
                cache_misses: 0,
                cache_evictions: 0,
                explorer_reused_count: 0,
                explorer_new_count: 0,
                operation_counts: vec![],
            },
        }
    }

    fn synthetic_event(id: u64) -> crate::diagnostics::Event {
        crate::diagnostics::Event {
            id,
            timestamp_ms: 0,
            operation: "query".into(),
            database: None,
            table: None,
            sql: "SELECT 1".into(),
            parameters: vec![],
            outcome: "Success".into(),
            duration_us: 1,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        }
    }
}
