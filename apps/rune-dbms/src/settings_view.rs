//! Host-agnostic Rune settings panel. Workers and persistence remain owned by
//! the host; callbacks only emit bounded typed actions and completions are
//! accepted by generation so a late load cannot overwrite a newer draft.

use crate::settings::{AppSettings, StartupMode, ThemeMode, TimestampDisplayMode};
use rune::{col, row, text, Cx, El, TextEdit, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, Kit, SegmentedControl, TextInput};

#[path = "appearance.rs"]
pub mod appearance;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsAction {
    Load {
        generation: u64,
    },
    Save {
        generation: u64,
        settings: AppSettings,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccentChangeIntent {
    Set(String),
    Reset,
}

pub struct SettingsViewState {
    pub settings: AppSettings,
    pub connect_timeout: TextEdit,
    pub query_timeout: TextEdit,
    /// Segmented selection shown in the panel. Only `apply_theme` copies this
    /// into `settings.theme_mode`, so an unsubmitted pick never recolors the app.
    pub theme_input: ThemeMode,
    pub loading: bool,
    pub saving: bool,
    /// Set only when a settings load failed. While true, every save path stays
    /// disarmed so a default draft can never overwrite the user's stored settings.
    pub load_failed: bool,
    pub message: String,
    pub error: Option<String>,
    pub accent_input: TextEdit,
    pub accent_error: Option<String>,
    /// Last validated, selected accent. The host uses this value for the shared theme;
    /// unsubmitted text in `accent_input` must not recolor the application.
    pub accent_applied: Option<String>,
    pub accent_customized: bool,
    shutdown_save: Option<Box<dyn FnOnce(AppSettings) + Send>>,
    generation: u64,
    pending_save: Option<AppSettings>,
    pending_save_generation: Option<u64>,
    observed_draft: Option<String>,
    autosave_deadline: Option<f64>,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        let settings = AppSettings::default();
        Self {
            connect_timeout: TextEdit::new(
                settings.effective_connect_timeout_seconds().to_string(),
            ),
            query_timeout: TextEdit::new(settings.effective_query_timeout_seconds().to_string()),
            settings,
            theme_input: ThemeMode::DEFAULT,
            loading: false,
            saving: false,
            load_failed: false,
            message: "Settings are stored on this Mac.".into(),
            error: None,
            accent_input: TextEdit::new(""),
            accent_error: None,
            accent_applied: None,
            accent_customized: false,
            shutdown_save: None,
            generation: 0,
            pending_save: None,
            pending_save_generation: None,
            observed_draft: None,
            autosave_deadline: None,
        }
    }
}

impl Drop for SettingsViewState {
    fn drop(&mut self) {
        if let Some(save) = self.shutdown_save.take() {
            // The runtime drops its state before app.run returns. Capture the
            // current controls even when the debounce has not run a final poll.
            // Invalid numeric text retains the last valid value, like Swift's
            // numeric binding; valid boundary values are clamped as on Apply.
            let mut snapshot = self.settings.clone();
            match parse_timeout(&self.connect_timeout.text) {
                Ok(value) => snapshot.connect_timeout_seconds = Some(value.clamp(1, 600) as u32),
                // save_settings requires both timeouts to be Some; an invalid
                // draft must not collapse the whole final save to nothing.
                Err(_) => {
                    snapshot.connect_timeout_seconds =
                        Some(snapshot.effective_connect_timeout_seconds());
                }
            }
            match parse_timeout(&self.query_timeout.text) {
                Ok(value) => snapshot.query_timeout_seconds = Some(value.clamp(1, 600) as u32),
                Err(_) => {
                    snapshot.query_timeout_seconds =
                        Some(snapshot.effective_query_timeout_seconds());
                }
            }
            save(snapshot);
        }
    }
}

impl SettingsViewState {
    /// Install only after a successful load or an explicit valid save. Default
    /// and synthetic states never write preferences just because they drop.
    pub fn install_shutdown_save(&mut self, save: impl FnOnce(AppSettings) + Send + 'static) {
        self.shutdown_save = Some(Box::new(save));
    }

    /// A snapshot from an earlier load must not be written on quit after that
    /// load is superseded, failed, or refused.
    fn disarm_shutdown_save(&mut self) {
        self.shutdown_save = None;
    }

    /// An error must not leave a past-due deadline that wakes with zero delay.
    fn disarm_autosave(&mut self) {
        self.autosave_deadline = None;
    }

    /// Apply a value read by the native host. Kept separate from `Default` so synthetic
    /// view tests never touch a developer's real preferences.
    pub fn initialize_accent(&mut self, stored_color: Option<&str>) {
        match stored_color.and_then(appearance::canonical6digit_rgb) {
            Some(hex) => {
                self.accent_input = TextEdit::new(hex.clone());
                self.accent_applied = Some(hex);
                self.accent_customized = true;
            }
            None => {
                self.accent_input = TextEdit::new("");
                self.accent_applied = None;
                self.accent_customized = false;
            }
        }
        self.accent_error = None;
    }

    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }
    pub fn begin_load(&mut self) -> SettingsAction {
        let generation = self.next_generation();
        self.loading = true;
        self.saving = false;
        self.load_failed = false;
        self.pending_save = None;
        self.disarm_shutdown_save();
        self.disarm_autosave();
        self.error = None;
        SettingsAction::Load { generation }
    }

    /// Explicit terminal state when the settings store cannot be reached, so a
    /// missing engine/handle never leaves the panel spinning forever. A later
    /// Retry starts a fresh `begin_load` and clears this state.
    pub fn fail_load_unavailable(&mut self) {
        self.loading = false;
        self.load_failed = true;
        self.saving = false;
        self.disarm_shutdown_save();
        self.disarm_autosave();
        self.error = Some("Settings are unavailable.".to_owned());
        self.message = "Settings are unavailable — Retry".to_owned();
    }
    pub fn begin_save(&mut self) -> Result<SettingsAction, String> {
        if self.load_failed {
            self.disarm_autosave();
            return Err("Settings could not be loaded.".to_owned());
        }
        let connect = match parse_timeout(&self.connect_timeout.text) {
            Ok(value) => value.clamp(1, 600) as u32,
            Err(reason) => {
                self.disarm_autosave();
                return Err(format!("Connection timeout {reason}"));
            }
        };
        let query = match parse_timeout(&self.query_timeout.text) {
            Ok(value) => value.clamp(1, 600) as u32,
            Err(reason) => {
                self.disarm_autosave();
                return Err(format!("Query timeout {reason}"));
            }
        };
        if self.connect_timeout.text.trim() != connect.to_string() {
            self.connect_timeout = TextEdit::new(connect.to_string());
        }
        if self.query_timeout.text.trim() != query.to_string() {
            self.query_timeout = TextEdit::new(query.to_string());
        }
        let mut settings = self.settings.clone();
        settings.connect_timeout_seconds = Some(connect);
        settings.query_timeout_seconds = Some(query);
        if settings.validate().is_err() {
            self.disarm_autosave();
            return Err("Review the timeout values and try again.".to_owned());
        }
        let generation = self.next_generation();
        self.saving = true;
        self.loading = false;
        self.error = None;
        self.pending_save = Some(settings.clone());
        self.pending_save_generation = Some(generation);
        Ok(SettingsAction::Save {
            generation,
            settings,
        })
    }
    pub fn accept_load(
        &mut self,
        generation: u64,
        result: Result<AppSettings, impl std::fmt::Display>,
    ) -> bool {
        if generation != self.generation || !self.loading {
            self.disarm_shutdown_save();
            return false;
        }
        self.loading = false;
        match result {
            Ok(settings) => {
                self.load_failed = false;
                self.connect_timeout =
                    TextEdit::new(settings.effective_connect_timeout_seconds().to_string());
                self.query_timeout =
                    TextEdit::new(settings.effective_query_timeout_seconds().to_string());
                self.theme_input = settings.theme_mode;
                self.settings = settings;
                self.observed_draft = Some(self.draft_signature());
                self.autosave_deadline = None;
                self.message = "Settings loaded.".into();
                self.error = None;
            }
            Err(_) => {
                self.load_failed = true;
                self.message = "Settings could not be loaded.".into();
                self.error = Some(self.message.clone());
                // A failed load must not arm an autosave of the default draft:
                // ~0.2s later that would overwrite the user's real preferences.
                // Observe the current draft as-is so no change is detected and
                // the load error stays visible until the user acts.
                self.observed_draft = Some(self.draft_signature());
                self.disarm_autosave();
                self.disarm_shutdown_save();
            }
        }
        true
    }

    /// Observe the mounted controls on Rune's monotonic poll clock. Returning
    /// an action only after the quiet period means idle windows still wake to
    /// flush edits, while text entry remains owned by TextEdit throughout.
    pub fn poll_autosave(&mut self, now: f64) -> Option<SettingsAction> {
        if self.loading || self.load_failed {
            return None;
        }
        let signature = self.draft_signature();
        if self.observed_draft.as_deref() != Some(signature.as_str()) {
            self.observed_draft = Some(signature);
            self.autosave_deadline = Some(now + 0.2);
            self.generation = self.generation.wrapping_add(1);
            self.error = None;
            return None;
        }
        if !self.saving
            && self
                .autosave_deadline
                .is_some_and(|deadline| now >= deadline)
        {
            self.autosave_deadline = None;
            let connect = match parse_timeout(&self.connect_timeout.text) {
                Ok(value) => value.clamp(1, 600),
                Err(reason) => {
                    self.error = Some(format!("Connection timeout {reason}"));
                    return None;
                }
            };
            let query = match parse_timeout(&self.query_timeout.text) {
                Ok(value) => value.clamp(1, 600),
                Err(reason) => {
                    self.error = Some(format!("Query timeout {reason}"));
                    return None;
                }
            };
            if self.connect_timeout.text.trim() != connect.to_string() {
                self.connect_timeout = TextEdit::new(connect.to_string());
            }
            if self.query_timeout.text.trim() != query.to_string() {
                self.query_timeout = TextEdit::new(query.to_string());
            }
            self.settings.connect_timeout_seconds = Some(connect as u32);
            self.settings.query_timeout_seconds = Some(query as u32);
            self.observed_draft = Some(self.draft_signature());
            return self.begin_save().ok();
        }
        None
    }

    pub fn autosave_wake_after(&self, now: f64) -> Option<std::time::Duration> {
        (!self.loading && !self.saving && !self.load_failed)
            .then_some(self.autosave_deadline)
            .flatten()
            .map(|deadline| std::time::Duration::from_secs_f64((deadline - now).max(0.0)))
    }

    fn draft_signature(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.settings.startup_mode.as_str(),
            self.settings.default_timestamp_mode.as_str(),
            self.settings.theme_mode.as_str(),
            self.connect_timeout.text,
            self.query_timeout.text
        )
    }
    pub fn accept_save(
        &mut self,
        generation: u64,
        result: Result<(), impl std::fmt::Display>,
    ) -> bool {
        if self.pending_save_generation != Some(generation) || !self.saving {
            return false;
        }
        self.pending_save_generation = None;
        self.saving = false;
        if generation != self.generation {
            self.pending_save = None;
            return false;
        }
        match result {
            Ok(()) => {
                if let Some(mut settings) = self.pending_save.take() {
                    // Controls can change before the next observation poll.
                    settings.startup_mode = self.settings.startup_mode;
                    settings.default_timestamp_mode = self.settings.default_timestamp_mode;
                    settings.theme_mode = self.settings.theme_mode;
                    self.settings = settings;
                }
                self.message = "Settings saved.".into();
                self.error = None;
            }
            Err(error) => {
                self.pending_save = None;
                let safe = match error.to_string().as_str() {
                    "Connection timeout could not be saved." => {
                        "Connection timeout could not be saved."
                    }
                    "Connection timeout was saved, but query timeout could not be saved." => {
                        "Connection timeout was saved, but query timeout could not be saved."
                    }
                    _ => "Settings could not be saved.",
                };
                self.message = safe.into();
                self.error = Some(safe.into());
            }
        }
        true
    }

    /// Commit the segmented selection. The shared theme reads only the applied
    /// value, so a stored-but-unconfirmed pick cannot recolor the application.
    pub fn apply_theme(&mut self) -> ThemeMode {
        self.settings.theme_mode = self.theme_input;
        self.settings.theme_mode
    }

    pub fn accent_intent(&mut self) -> Result<AccentChangeIntent, &'static str> {
        let Some(hex) = appearance::canonical6digit_rgb(&self.accent_input.text) else {
            self.accent_error = Some("Enter a six-digit RGB color, such as #0A7082.".into());
            return Err("invalid accent hex");
        };
        self.accent_input = TextEdit::new(hex.clone());
        self.accent_applied = Some(hex.clone());
        self.accent_customized = true;
        self.accent_error = None;
        Ok(AccentChangeIntent::Set(hex))
    }

    pub fn reset_accent(&mut self) -> AccentChangeIntent {
        self.accent_input = TextEdit::new("");
        self.accent_applied = None;
        self.accent_customized = false;
        self.accent_error = None;
        AccentChangeIntent::Reset
    }
}

fn parse_timeout(raw: &str) -> Result<i64, &'static str> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| "must be a whole number")
}

fn accent_preset_is_active(state: &SettingsViewState, name: &str, hex: &str) -> bool {
    let applied = state.accent_applied.as_deref();
    if name == "Teal" {
        // The built-in teal is the absence of a custom accent, so it stays
        // selected until another preset is picked or a custom hex is applied.
        applied.map_or(true, |value| value.eq_ignore_ascii_case(hex))
    } else {
        applied.is_some_and(|value| value.eq_ignore_ascii_case(hex))
    }
}

/// The host stores the model and queues actions for off-thread execution.
pub trait SettingsHost: 'static {
    fn settings_state(&self) -> &SettingsViewState;
    fn settings_state_mut(&mut self) -> &mut SettingsViewState;
    fn dispatch_settings(&mut self, action: SettingsAction);
    /// Clear a failed-load latch and re-issue the settings load.
    fn retry_settings_load(&mut self);
    /// Persist one app-local accent change separately from engine settings.
    fn accent_changed(&mut self, intent: AccentChangeIntent) {
        #[cfg(target_os = "macos")]
        {
            let mut preferences = appearance::AccentPreferences::new(
                appearance::NativeAccentPreferenceStore::default(),
            );
            match intent {
                AccentChangeIntent::Set(hex) => {
                    preferences.set_color(&hex);
                }
                AccentChangeIntent::Reset => preferences.reset(),
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = intent;
    }
}

pub fn view<H: SettingsHost>(host: &H, _: &mut Cx<H>, kit: &Kit, _layer: &mut Vec<El>) -> El {
    let state = host.settings_state();
    let t = &kit.c;
    let connect = TextInput::new(&state.connect_timeout)
        .label("Connect timeout:")
        .placeholder("Seconds")
        .width(Some(100.0))
        .disabled(state.loading)
        .on_edit(|host: &mut H| &mut host.settings_state_mut().connect_timeout)
        .build(kit);
    let query = TextInput::new(&state.query_timeout)
        .label("Query timeout:")
        .placeholder("Seconds")
        .width(Some(100.0))
        .disabled(state.loading)
        .on_edit(|host: &mut H| &mut host.settings_state_mut().query_timeout)
        .build(kit);
    let theme_labels = ["System", "Light", "Dark"];
    let theme_selected = match state.theme_input {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    };
    let mut theme_segment = SegmentedControl::new(&theme_labels, Some(theme_selected))
        .label("Appearance")
        .fit();
    if state.loading || state.saving {
        for i in 0..theme_labels.len() {
            theme_segment = theme_segment.segment_state(i, rune_kit::State::Disabled);
        }
    }
    let theme_segment = theme_segment
        .on_pick(|host: &mut H, index: usize, _: &mut Tx| {
            host.settings_state_mut().theme_input = match index {
                1 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
        })
        .build(kit)
        .key("theme-mode-segmented");
    let theme_apply = Button::new("Apply theme")
        .variant(ButtonVariant::Neutral)
        .disabled(state.loading || state.saving)
        .on_press(|host: &mut H| {
            host.settings_state_mut().apply_theme();
        })
        .build(kit)
        .key("theme-mode-apply");
    let accent_input = TextInput::new(&state.accent_input)
        .label("Accent color hex")
        .placeholder("#0A7082")
        .width(Some(150.0))
        .disabled(state.loading || state.saving)
        .on_edit(|host: &mut H| &mut host.settings_state_mut().accent_input)
        .build(kit)
        .key("accent-color-input");
    let accent_swatches = [
        ("Teal", "#0A7082"),
        ("Blue", "#1A73E8"),
        ("Violet", "#805AD5"),
        ("Red", "#D93025"),
        ("Green", "#16834A"),
        ("Amber", "#B86A00"),
    ]
    .into_iter()
    .fold(
        row().key("accent-presets").gap(6.0),
        |presets, (name, hex)| {
            let is_teal = name == "Teal";
            presets.child(
                Button::new(name)
                    .variant(if accent_preset_is_active(state, name, hex) {
                        ButtonVariant::Submit
                    } else {
                        ButtonVariant::Neutral
                    })
                    .disabled(state.loading || state.saving)
                    .label_with(move |font, ink| {
                        let dot = crate::theme::color(hex);
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(row().w(10.0).h(10.0).radius(5.0).fill(dot))
                            .child(text(name).font(font).color(ink))
                    })
                    .on_press(move |host: &mut H| {
                        if is_teal {
                            let intent = host.settings_state_mut().reset_accent();
                            host.accent_changed(intent);
                            return;
                        }
                        let model = host.settings_state_mut();
                        model.accent_input = TextEdit::new(hex);
                        model.accent_applied = Some(hex.into());
                        model.accent_customized = true;
                        model.accent_error = None;
                        host.accent_changed(AccentChangeIntent::Set(hex.into()));
                    })
                    .build(kit)
                    .key(format!("accent-preset-{}", name.to_lowercase())),
            )
        },
    );
    let apply_accent = Button::new("Apply color")
        .variant(ButtonVariant::Neutral)
        .disabled(state.loading || state.saving)
        .on_press(|host: &mut H| {
            let intent = match host.settings_state_mut().accent_intent() {
                Ok(intent) => intent,
                Err(_) => return,
            };
            host.accent_changed(intent);
        })
        .build(kit)
        .key("accent-color-apply");
    let reset_accent = Button::new("Reset to default")
        .variant(ButtonVariant::Neutral)
        .disabled(state.loading || state.saving || !state.accent_customized)
        .on_press(|host: &mut H| {
            let intent = host.settings_state_mut().reset_accent();
            host.accent_changed(intent);
        })
        .build(kit)
        .key("accent-color-reset");
    let accent_status = text(state.accent_error.as_deref().unwrap_or(
        "Applies to selection, focus, and prominent controls. Reset restores the built-in teal.",
    ))
    .font(TextStyle::new(12.0, 430.0))
    .wrap()
    .color(if state.accent_error.is_some() {
        t.danger.fg
    } else {
        t.text_muted
    });
    let startup_labels = ["Resume last session", "Start fresh"];
    let startup_selected = match state.settings.startup_mode {
        StartupMode::Resume => 0,
        StartupMode::Fresh => 1,
    };
    let mut startup_segment = SegmentedControl::new(&startup_labels, Some(startup_selected))
        .label("Startup mode")
        .fit();
    if state.loading || state.saving {
        for i in 0..startup_labels.len() {
            startup_segment = startup_segment.segment_state(i, rune_kit::State::Disabled);
        }
    }
    let startup_segment = startup_segment
        .on_pick(|host: &mut H, index: usize, _: &mut Tx| {
            host.settings_state_mut().settings.startup_mode = match index {
                1 => StartupMode::Fresh,
                _ => StartupMode::Resume,
            };
        })
        .build(kit)
        .key("startup-mode-segmented");
    let startup_explanation = match state.settings.startup_mode {
        StartupMode::Resume => {
            "Reopen your tabs and reconnect. Table data is always queried fresh from the server."
        }
        StartupMode::Fresh => "Open with a single blank tab.",
    };
    let timestamp_options = ["Raw", "Local", "UTC", "Relative"];
    let timestamp_selected = match state.settings.default_timestamp_mode {
        TimestampDisplayMode::Raw => 0,
        TimestampDisplayMode::Local => 1,
        TimestampDisplayMode::Utc => 2,
        TimestampDisplayMode::Relative => 3,
    };
    let mut timestamp = SegmentedControl::new(&timestamp_options, Some(timestamp_selected))
        .label("Default timestamp display")
        .fit();
    if state.loading || state.saving {
        for i in 0..timestamp_options.len() {
            timestamp = timestamp.segment_state(i, rune_kit::State::Disabled);
        }
    }
    let timestamp = timestamp
        .on_pick(|host: &mut H, index: usize, _: &mut Tx| {
            let mode = match index {
                1 => TimestampDisplayMode::Local,
                2 => TimestampDisplayMode::Utc,
                3 => TimestampDisplayMode::Relative,
                _ => TimestampDisplayMode::Raw,
            };
            host.settings_state_mut().settings.default_timestamp_mode = mode;
        })
        .build(kit)
        .key("default-timestamp-mode");
    let retry_load = Button::new("Retry")
        .variant(ButtonVariant::Neutral)
        .disabled(state.loading)
        .on_press(|host: &mut H| host.retry_settings_load())
        .build(kit)
        .key("settings-retry-load");
    let retry_load = row().key("settings-retry").child(retry_load);
    let status_message = if state.loading {
        "Loading settings…"
    } else {
        state.error.as_deref().unwrap_or(&state.message)
    };
    let status = text(status_message)
        .key("settings-status")
        .font(TextStyle::new(12.0, 430.0))
        .color(if state.error.is_some() {
            t.danger.fg
        } else {
            t.text_muted
        });
    let mut panel = col()
        .key("settings-panel")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .gap(10.0)
        .padding(16.0)
        .fill(t.bg_base)
        .child(
            text("Settings")
                .role("heading")
                .level(1)
                .font(TextStyle::new(22.0, 650.0))
                .color(t.text_base),
        )
        .child(status)
        .child(
            text("Startup, display, accent, and connection preferences stored on this Mac.")
                .font(TextStyle::new(13.0, 430.0))
                .color(t.text_muted),
        )
        .child(
            text("On startup")
                .role("heading")
                .level(2)
                .font(TextStyle::new(15.0, 620.0))
                .color(t.text_base),
        )
        .child(row().gap(8.0).child(startup_segment))
        .child(
            text(startup_explanation)
                .font(TextStyle::new(12.0, 430.0))
                .color(t.text_muted),
        )
        .child(
            text("Timeouts")
                .role("heading")
                .level(2)
                .font(TextStyle::new(15.0, 620.0))
                .color(t.text_base),
        )
        .child(
            row()
                .gap(14.0)
                .child(
                    col()
                        .gap(6.0)
                        .child(
                            text("Connection (seconds)")
                                .font(kit.ty.small)
                                .color(t.text_muted),
                        )
                        .child(connect),
                )
                .child(
                    col()
                        .gap(6.0)
                        .child(
                            text("Query (seconds)")
                                .font(kit.ty.small)
                                .color(t.text_muted),
                        )
                        .child(query),
                ),
        )
        .child(
            text("How long to wait when opening a connection or running a table/query page fetch, from 1 to 600 seconds.")
                .font(TextStyle::new(12.0, 430.0))
                .wrap()
                .color(t.text_muted),
        )
        .child(
            text("Accent color")
                .role("heading")
                .level(2)
                .font(TextStyle::new(15.0, 620.0))
                .color(t.text_base),
        )
        .child(
            row()
                .gap(10.0)
                .center_y()
                .child(
                    text("Theme")
                        .font(kit.ty.small)
                        .color(t.text_muted)
                        .w(52.0),
                )
                .child(theme_segment)
                .child(theme_apply),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(accent_input)
                .child(apply_accent)
                .child(reset_accent),
        )
        .child(
            text("Press Apply color to use this hex")
                .font(TextStyle::new(11.0, 430.0))
                .color(t.text_muted),
        )
        .child(accent_swatches)
        .child(accent_status)
        .child(
            text("Datetime display")
                .role("heading")
                .level(2)
                .font(TextStyle::new(15.0, 620.0))
                .color(t.text_base),
        )
        .child(row().gap(10.0).center_y().child(timestamp))
        .child(
            text("Default display for datetime columns. Copy, filter, and edit always use the canonical database value.")
                .font(TextStyle::new(12.0, 430.0))
                .wrap()
                .color(t.text_muted),
        );
    if state.load_failed {
        panel = panel.child(row().gap(8.0).center_y().child(retry_load));
    }
    panel
}

pub fn request_load<H: SettingsHost>(host: &mut H) {
    let action = host.settings_state_mut().begin_load();
    host.dispatch_settings(action);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::collections::HashMap;

    struct Host {
        state: SettingsViewState,
        actions: Vec<SettingsAction>,
        accent_actions: Vec<AccentChangeIntent>,
        accent_preferences: appearance::AccentPreferences<MemoryAccentStore>,
    }

    #[derive(Default)]
    struct MemoryAccentStore(HashMap<String, String>);
    impl appearance::AccentPreferenceStore for MemoryAccentStore {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: &str) {
            self.0.insert(key.into(), value.into());
        }
    }

    impl Default for Host {
        fn default() -> Self {
            Self {
                state: SettingsViewState::default(),
                actions: Vec::new(),
                accent_actions: Vec::new(),
                accent_preferences: appearance::AccentPreferences::new(MemoryAccentStore::default()),
            }
        }
    }
    impl SettingsHost for Host {
        fn settings_state(&self) -> &SettingsViewState {
            &self.state
        }
        fn settings_state_mut(&mut self) -> &mut SettingsViewState {
            &mut self.state
        }
        fn dispatch_settings(&mut self, action: SettingsAction) {
            self.actions.push(action);
        }
        fn retry_settings_load(&mut self) {
            request_load(self);
        }
        fn accent_changed(&mut self, intent: AccentChangeIntent) {
            self.accent_actions.push(intent.clone());
            match intent {
                AccentChangeIntent::Set(hex) => {
                    self.accent_preferences.set_color(&hex);
                }
                AccentChangeIntent::Reset => self.accent_preferences.reset(),
            }
        }
    }
    fn runtime_view(host: &Host, cx: &mut Cx<Host>) -> El {
        let base = appearance::base_kit_for_cx(cx);
        let kit = appearance::kit_with_accent(&base, host.state.accent_applied.as_deref());
        let mut layer = Vec::new();
        view(host, cx, &kit, &mut layer)
    }
    fn click(runtime: &mut Runtime<Host>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
            .rect;
        let p = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(p.0, p.1);
        runtime.pointer_up(p.0, p.1);
        runtime.frame(1.0 / 60.0);
    }
    fn click_radio(runtime: &mut Runtime<Host>, label: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|e| e.role == "radio" && e.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("{label} radio mounted"))
            .rect;
        let p = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(p.0, p.1);
        runtime.pointer_up(p.0, p.1);
        runtime.frame(1.0 / 60.0);
    }
    #[test]
    fn unavailable_load_latches_a_retry_state_and_a_fresh_begin_load_clears_it() {
        let mut state = SettingsViewState::default();
        let load = state.begin_load();
        assert!(state.loading);
        state.fail_load_unavailable();
        assert!(!state.loading);
        assert!(state.load_failed);
        assert!(state
            .error
            .as_deref()
            .is_some_and(|error| error.contains("unavailable")));
        assert!(state.message.contains("Retry"));
        assert!(matches!(load, SettingsAction::Load { .. }));

        let retry = state.begin_load();
        assert!(state.loading);
        assert!(!state.load_failed);
        assert!(state.error.is_none());
        assert!(matches!(retry, SettingsAction::Load { .. }));
    }

    #[test]
    fn timeout_defaults_resolve_to_engine_values() {
        let s = AppSettings::default();
        assert_eq!(s.effective_connect_timeout_seconds(), 10);
        assert_eq!(s.effective_query_timeout_seconds(), 60);
    }

    #[test]
    fn loading_and_save_failure_statuses_stay_visible_near_heading_at_both_sizes() {
        for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
            for (loading, message, error) in [
                (true, "Loading settings…", None),
                (
                    false,
                    "Settings could not be saved.",
                    Some("Settings could not be saved."),
                ),
            ] {
                let mut host = Host::default();
                host.state.loading = loading;
                host.state.message = message.into();
                host.state.error = error.map(str::to_owned);
                let mut runtime =
                    Runtime::new(host, runtime_view, (width, height), Env::new(true, 1.0));
                runtime.frame(0.0);
                let elements = runtime.elements();
                let status = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("settings-status"))
                    .expect("mounted settings status");
                let heading = elements
                    .iter()
                    .find(|element| element.text.as_deref() == Some("Settings"))
                    .expect("mounted settings heading");
                assert_eq!(status.text.as_deref(), Some(message));
                assert!(status.visible[3] > 0.0, "status is clipped: {status:?}");
                assert!(
                    status.rect[1] >= heading.rect[1]
                        && status.rect[1] + status.rect[3] <= height + 1.0
                        && status.rect[1] < 110.0,
                    "status must remain near the visible heading at {width}x{height}: {status:?}"
                );
            }
        }
    }

    #[test]
    fn accent_initialization_is_canonical_and_invalid_or_missing_resets_to_default() {
        let mut state = SettingsViewState::default();
        state.initialize_accent(Some("  0aB1c2  "));
        assert_eq!(state.accent_input.text, "#0AB1C2");
        assert_eq!(state.accent_applied.as_deref(), Some("#0AB1C2"));
        assert!(state.accent_customized);
        state.initialize_accent(Some("#FFF"));
        assert!(state.accent_input.text.is_empty());
        assert_eq!(state.accent_applied, None);
        assert!(!state.accent_customized);
        state.initialize_accent(None);
        assert!(state.accent_input.text.is_empty());
        assert_eq!(state.accent_applied, None);
        assert!(!state.accent_customized);
    }

    #[test]
    fn accent_draft_does_not_change_applied_value_until_validated() {
        let mut state = SettingsViewState::default();
        state.initialize_accent(Some("#0A7082"));
        state.accent_input.text = "#123456".into();
        assert_eq!(state.accent_applied.as_deref(), Some("#0A7082"));
        assert!(matches!(
            state.accent_intent(),
            Ok(AccentChangeIntent::Set(ref hex)) if hex == "#123456"
        ));
        assert_eq!(state.accent_applied.as_deref(), Some("#123456"));
        assert_eq!(state.reset_accent(), AccentChangeIntent::Reset);
        assert_eq!(state.accent_applied, None);
    }
    #[test]
    fn theme_selection_does_not_apply_until_confirmed() {
        let mut state = SettingsViewState::default();
        assert_eq!(state.settings.theme_mode, ThemeMode::System);
        state.theme_input = ThemeMode::Dark;
        assert_eq!(
            state.settings.theme_mode,
            ThemeMode::System,
            "an unsubmitted segmented selection must not recolor the app"
        );
        assert_eq!(state.apply_theme(), ThemeMode::Dark);
        assert_eq!(state.settings.theme_mode, ThemeMode::Dark);
    }

    #[test]
    fn mounted_theme_segment_only_recolor_after_apply() {
        let mut runtime = Runtime::new(
            Host::default(),
            runtime_view,
            (900.0, 1400.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let dark = runtime
            .elements()
            .into_iter()
            .find(|e| e.role == "radio" && e.label.as_deref() == Some("Dark"))
            .expect("Dark theme segment mounted")
            .rect;
        let (x, y) = (dark[0] + dark[2] / 2.0, dark[1] + dark[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.state.theme_input, ThemeMode::Dark);
        assert_eq!(
            runtime.state.state.settings.theme_mode,
            ThemeMode::System,
            "picking a segment alone must not change the applied theme"
        );

        click(&mut runtime, "theme-mode-apply");
        assert_eq!(runtime.state.state.settings.theme_mode, ThemeMode::Dark);
    }

    #[test]
    fn invalid_timeout_does_not_emit_save_action() {
        let mut s = SettingsViewState::default();
        s.connect_timeout.text = "0".into();
        let SettingsAction::Save { settings, .. } = s.begin_save().unwrap() else {
            unreachable!()
        };
        assert_eq!(settings.connect_timeout_seconds, Some(1));
        s.connect_timeout.text = "10".into();
        s.query_timeout.text = "bad".into();
        assert!(s.begin_save().is_err());
        s.query_timeout.text = "60".into();
        assert!(matches!(s.begin_save(), Ok(SettingsAction::Save { .. })));
    }

    #[test]
    fn mounted_settings_autosave_coalesces_and_wakes_at_quiet_deadline() {
        let mut state = SettingsViewState::default();
        state.observed_draft = Some(state.draft_signature());
        // Establish the first observed draft without creating an edit.
        state.poll_autosave(1.0);
        state.settings.startup_mode = StartupMode::Fresh;
        assert!(state.poll_autosave(2.0).is_none());
        state.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        state.connect_timeout.text = "700".into();
        state.query_timeout.text = "-2".into();
        assert!(state.poll_autosave(2.1).is_none());
        assert_eq!(
            state.autosave_wake_after(2.1),
            Some(std::time::Duration::from_millis(200))
        );
        assert!(state.poll_autosave(2.29).is_none());
        let SettingsAction::Save {
            settings,
            generation,
        } = state.poll_autosave(2.31).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(settings.startup_mode, StartupMode::Fresh);
        assert_eq!(settings.default_timestamp_mode, TimestampDisplayMode::Utc);
        assert_eq!(settings.connect_timeout_seconds, Some(600));
        assert_eq!(settings.query_timeout_seconds, Some(1));
        assert!(state.accept_save(generation, Ok::<_, String>(())));
    }

    #[test]
    fn autosave_reports_invalid_timeout_instead_of_silently_discarding_the_edit() {
        let mut state = SettingsViewState::default();
        state.observed_draft = Some(state.draft_signature());
        state.poll_autosave(1.0);
        state.connect_timeout.text = "abc".into();
        assert!(state.poll_autosave(1.1).is_none());
        assert!(state.poll_autosave(1.4).is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("Connection timeout must be a whole number")
        );
        assert!(state.autosave_wake_after(1.4).is_none());

        state.connect_timeout.text = "45".into();
        state.query_timeout.text = "xyz".into();
        assert!(state.poll_autosave(1.5).is_none());
        assert!(state.poll_autosave(1.8).is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("Query timeout must be a whole number")
        );
    }

    #[test]
    fn stale_save_completion_cannot_replace_newer_edit_and_text_stays_editable() {
        let mut state = SettingsViewState::default();
        state.observed_draft = Some(state.draft_signature());
        state.poll_autosave(1.0);
        state.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        state.settings.startup_mode = StartupMode::Fresh;
        assert!(state.poll_autosave(1.1).is_none());
        let SettingsAction::Save { generation, .. } = state.poll_autosave(1.3).unwrap() else {
            unreachable!()
        };
        state.connect_timeout.text = "45".into();
        state.settings.default_timestamp_mode = TimestampDisplayMode::Raw;
        assert!(state.poll_autosave(1.31).is_none());
        assert!(!state.accept_save(generation, Ok::<_, String>(())));
        assert_eq!(state.connect_timeout.text, "45");
        assert_eq!(state.settings.startup_mode, StartupMode::Fresh);
        assert_eq!(
            state.settings.default_timestamp_mode,
            TimestampDisplayMode::Raw
        );
        assert!(!state.saving);
    }
    #[test]
    fn old_save_completion_cannot_clear_newer_save_ownership() {
        let mut state = SettingsViewState::default();
        let SettingsAction::Save {
            generation: old, ..
        } = state.begin_save().unwrap()
        else {
            unreachable!()
        };
        state.connect_timeout = TextEdit::new("38");
        let SettingsAction::Save {
            generation: current,
            ..
        } = state.begin_save().unwrap()
        else {
            unreachable!()
        };
        assert!(!state.accept_save(old, Ok::<_, String>(())));
        assert!(state.saving);
        assert_eq!(state.pending_save_generation, Some(current));
        assert!(state.accept_save(current, Ok::<_, String>(())));
        assert_eq!(state.settings.connect_timeout_seconds, Some(38));
    }

    #[test]
    fn autosave_waits_for_slow_load_without_invalidating_or_saving_defaults() {
        let mut state = SettingsViewState::default();
        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        assert!(state.poll_autosave(1.0).is_none());
        assert!(state.poll_autosave(2.0).is_none());
        assert!(state.autosave_wake_after(2.0).is_none());
        let mut loaded = AppSettings::default();
        loaded.connect_timeout_seconds = Some(47);
        assert!(state.accept_load(generation, Ok::<_, String>(loaded)));
        assert_eq!(state.connect_timeout.text, "47");
        assert!(state.poll_autosave(3.0).is_none());
        assert!(state.autosave_wake_after(3.0).is_none());
    }

    #[test]
    fn failed_load_never_arms_autosave_of_default_draft() {
        let mut state = SettingsViewState::default();
        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        assert!(state.accept_load(generation, Err("settings store unreadable")));
        assert_eq!(
            state.error.as_deref(),
            Some("Settings could not be loaded.")
        );
        // A failed load must not make the unchanged default draft look like a
        // new edit: no save may be armed and the error must stay visible.
        for now in [1.0, 1.2, 1.5, 2.0, 5.0] {
            assert!(state.poll_autosave(now).is_none(), "save armed at {now}");
            assert!(state.autosave_wake_after(now).is_none());
            assert_eq!(
                state.error.as_deref(),
                Some("Settings could not be loaded.")
            );
        }
    }

    #[test]
    fn stale_completion_is_ignored_and_errors_are_redacted() {
        let mut s = SettingsViewState::default();
        let SettingsAction::Load { generation } = s.begin_load() else {
            unreachable!()
        };
        let _save = s.begin_save().unwrap();
        assert!(!s.accept_load(generation, Ok::<_, String>(AppSettings::default())));
        let SettingsAction::Save { generation, .. } = _save else {
            unreachable!()
        };
        assert!(s.accept_save(generation, Err("secret path /private/token")));
        assert_eq!(s.error.as_deref(), Some("Settings could not be saved."));
    }

    #[test]
    fn selected_timestamp_mode_is_included_in_the_save_action() {
        let mut state = SettingsViewState::default();
        state.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        let SettingsAction::Save { settings, .. } = state.begin_save().unwrap() else {
            unreachable!()
        };
        assert_eq!(settings.default_timestamp_mode, TimestampDisplayMode::Utc);
    }

    #[test]
    fn mounted_startup_choices_dispatch_selected_mode_and_render_at_both_sizes() {
        use rune::tooling::{headless, Args};
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let factory = Host::default;
            let mut runtime = Runtime::new(
                factory(),
                runtime_view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let tree = runtime
                .elements()
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("settings-panel"))
                        || e.text.is_some()
                })
                .map(|e| format!("{:?} {:?} {:?}", e.key, e.text, e.rect))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                tree.contains("Resume last session")
                    && tree.contains("Start fresh")
                    && tree.contains("Reopen your tabs")
                    && tree.contains("Accent color")
                    && tree.contains("Apply color")
                    && tree.contains("Reset to default")
                    && tree.contains("Press Apply color to use this hex")
                    && tree.contains(
                        "Startup, display, accent, and connection preferences stored on this Mac.",
                    )
                    && tree.contains("Blue")
                    && tree.contains("Amber"),
                "{tree}"
            );
            let dir = std::env::temp_dir().join("mydbms-rune-startup-settings");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("tree-{width}x{height}.txt")), &tree).unwrap();
            let path = dir.join(format!("settings-{width}x{height}.png"));
            let tree_path = dir.join(format!("settings-{width}x{height}.tree.json"));
            let spec = rune::AppSpec::new(
                "MyDBMS Rune settings",
                (width as f32, height as f32),
                factory,
                runtime_view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--tree".into(),
                tree_path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(rune::App::new(spec).windowless(), args);
            let png = std::fs::read(path).unwrap();
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
            let accessibility_tree = std::fs::read_to_string(tree_path).unwrap();
            assert!(
                accessibility_tree.contains("Accent color"),
                "{accessibility_tree}"
            );
            assert!(accessibility_tree.contains("Blue"), "{accessibility_tree}");
        }

        let mut runtime = Runtime::new(
            Host::default(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        click_radio(&mut runtime, "Start fresh");
        assert_eq!(
            runtime.state.state.settings.startup_mode,
            StartupMode::Fresh
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| { element.text.as_deref() == Some("Open with a single blank tab.") }));
        click_radio(&mut runtime, "Resume last session");
        assert_eq!(
            runtime.state.state.settings.startup_mode,
            StartupMode::Resume
        );
        // Autosave is the sole persistence path: the selected startup mode must
        // reach the emitted Save action once the quiet period elapses.
        runtime.state.state.observed_draft = None;
        assert!(runtime.state.state.poll_autosave(1.0).is_none());
        let SettingsAction::Save { settings, .. } = runtime.state.state.poll_autosave(1.3).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(settings.startup_mode, StartupMode::Resume);
    }

    #[test]
    fn last_settings_section_is_reachable_after_wheel_at_compact_and_large_sizes() {
        for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = crate::State::default();
            state.route = crate::Route::Settings;
            let mut runtime =
                Runtime::new(state, crate::view, (width, height), Env::new(true, 1.0));
            runtime.frame(0.0);
            let before = runtime
                .elements()
                .into_iter()
                .find(|element| element.text.as_deref() == Some("Datetime display"))
                .expect("Last settings section is mounted")
                .rect;
            runtime.wheel(width * 0.65, height * 0.7, -1600.0);
            runtime.frame(1.0 / 60.0);
            let section = runtime
                .elements()
                .into_iter()
                .find(|element| element.text.as_deref() == Some("Datetime display"))
                .expect("Last settings section remains mounted");
            let after = section.rect;
            assert!(
                section.visible[3] >= after[3] - 1.0,
                "Last settings section should be fully visible after wheel at {width}x{height}: before={before:?}, after={after:?}, visible={:?}",
                section.visible
            );
        }
    }

    #[test]
    fn accent_preset_row_mounts_all_six_color_keys() {
        let mut runtime = Runtime::new(
            Host::default(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let mut keys = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .filter(|key| key.starts_with("accent-preset-"))
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "accent-preset-amber",
                "accent-preset-blue",
                "accent-preset-green",
                "accent-preset-red",
                "accent-preset-teal",
                "accent-preset-violet",
            ]
        );
    }

    #[test]
    fn native_accent_controls_emit_valid_set_and_reset_intents() {
        let mut runtime = Runtime::new(
            Host::default(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert_eq!(runtime.state.accent_preferences.stored_color(), None);
        click(&mut runtime, "accent-preset-blue");
        assert_eq!(
            runtime.state.accent_actions,
            [AccentChangeIntent::Set("#1A73E8".into())]
        );
        assert_eq!(
            runtime.state.accent_preferences.stored_color().as_deref(),
            Some("#1A73E8")
        );
        click(&mut runtime, "accent-color-reset");
        assert_eq!(
            runtime.state.accent_actions.last(),
            Some(&AccentChangeIntent::Reset)
        );
        assert_eq!(
            runtime.state.accent_preferences.stored_color().as_deref(),
            Some("")
        );

        let input = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("accent-color-input"))
            .unwrap()
            .rect;
        let (x, y) = (input[0] + input[2] / 2.0, input[1] + input[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        for character in "#12ab34".chars() {
            runtime.key(rune::KeyEvent {
                key: rune::Key::Text(character.to_string()),
                mods: Default::default(),
            });
        }
        runtime.frame(1.0 / 60.0);
        click(&mut runtime, "accent-color-apply");
        assert_eq!(
            runtime.state.accent_actions.last(),
            Some(&AccentChangeIntent::Set("#12AB34".into()))
        );
        assert_eq!(runtime.state.state.accent_input.text, "#12AB34");
        assert_eq!(
            runtime.state.state.accent_applied.as_deref(),
            Some("#12AB34")
        );

        runtime.state.state.accent_input.text = "#FFF".into();
        click(&mut runtime, "accent-color-apply");
        assert_eq!(runtime.state.accent_actions.len(), 3);
        assert!(runtime.state.state.accent_error.is_some());
    }

    #[test]
    fn failed_load_disarms_save_and_retry_reissues_the_load() {
        let mut host = Host::default();
        let SettingsAction::Load { generation } = host.state.begin_load() else {
            unreachable!()
        };
        assert!(host
            .state
            .accept_load(generation, Err("settings store unreadable")));
        host.actions.clear();

        // The explicit save path is disarmed: no default draft can overwrite
        // the user's real stored settings after a failed load.
        assert!(host.state.begin_save().is_err());
        assert!(host.actions.is_empty());
        assert!(!host
            .actions
            .iter()
            .any(|a| matches!(a, SettingsAction::Save { .. })));

        // Autosave stays disarmed even if the visible draft is edited.
        host.state.connect_timeout.text = "42".into();
        assert!(host.state.poll_autosave(2.0).is_none());
        assert!(host.state.poll_autosave(2.5).is_none());
        assert!(host.state.autosave_wake_after(2.5).is_none());
        assert!(host.actions.is_empty());

        // Retry clears the failure latch and re-issues a fresh load.
        host.retry_settings_load();
        assert!(!host.state.load_failed);
        assert!(host.state.loading);
        assert!(host
            .actions
            .iter()
            .any(|a| matches!(a, SettingsAction::Load { .. })));
        assert!(host.state.begin_save().is_ok());
    }

    #[test]
    fn retry_control_appears_only_after_failed_load() {
        let mut clean = Runtime::new(
            Host::default(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        clean.frame(0.0);
        assert!(!clean
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("settings-retry-load")));

        let mut host = Host::default();
        let SettingsAction::Load { generation } = host.state.begin_load() else {
            unreachable!()
        };
        assert!(host.state.accept_load(generation, Err("unreadable")));
        let mut runtime = Runtime::new(host, runtime_view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("settings-retry-load")));

        click(&mut runtime, "settings-retry-load");
        assert!(runtime
            .state
            .actions
            .iter()
            .any(|a| matches!(a, SettingsAction::Load { .. })));
    }

    #[test]
    fn teal_preset_uses_builtin_default_and_is_active_without_custom_accent() {
        let state = SettingsViewState::default();
        assert!(accent_preset_is_active(&state, "Teal", "#0A7082"));
        assert!(!accent_preset_is_active(&state, "Blue", "#1A73E8"));

        let mut runtime = Runtime::new(
            Host::default(),
            runtime_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        click(&mut runtime, "accent-preset-blue");
        assert!(!accent_preset_is_active(
            &runtime.state.state,
            "Teal",
            "#0A7082"
        ));

        // Clicking Teal clears the custom hex instead of writing #0A7082 as a
        // custom accent, so the built-in adaptive teal remains in effect.
        click(&mut runtime, "accent-preset-teal");
        assert_eq!(
            runtime.state.accent_actions.last(),
            Some(&AccentChangeIntent::Reset)
        );
        assert_eq!(runtime.state.state.accent_applied, None);
        assert!(!runtime.state.state.accent_customized);
        assert!(runtime.state.state.accent_input.text.is_empty());
        assert_eq!(
            runtime.state.accent_preferences.stored_color().as_deref(),
            Some("")
        );
        assert!(accent_preset_is_active(
            &runtime.state.state,
            "Teal",
            "#0A7082"
        ));
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn shutdown_captures_current_controls_before_debounce_or_final_poll() {
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
        state.connect_timeout = TextEdit::new("23");
        state.query_timeout = TextEdit::new("999");
        state.settings.startup_mode = StartupMode::Fresh;
        state.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        drop(state);
        let settings = received.lock().unwrap().clone().unwrap();
        assert_eq!(settings.connect_timeout_seconds, Some(23));
        assert_eq!(settings.query_timeout_seconds, Some(600));
        assert_eq!(settings.startup_mode, StartupMode::Fresh);
        assert_eq!(settings.default_timestamp_mode, TimestampDisplayMode::Utc);
    }

    #[test]
    fn shutdown_preserves_edits_after_save_before_observation_poll() {
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
        let SettingsAction::Save { generation, .. } = state.begin_save().unwrap() else {
            unreachable!()
        };
        state.connect_timeout = TextEdit::new("37");
        state.settings.startup_mode = StartupMode::Fresh;
        state.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        assert!(state.accept_save(generation, Ok::<_, String>(())));
        drop(state);
        let value = received.lock().unwrap().clone().unwrap();
        assert_eq!(value.connect_timeout_seconds, Some(37));
        assert_eq!(value.startup_mode, StartupMode::Fresh);
        assert_eq!(value.default_timestamp_mode, TimestampDisplayMode::Utc);
    }

    #[test]
    fn shutdown_keeps_valid_values_for_invalid_draft_and_default_has_no_writer() {
        let state = SettingsViewState::default();
        assert!(state.shutdown_save.is_none());
        drop(state);
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        state.settings.connect_timeout_seconds = Some(42);
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
        state.connect_timeout = TextEdit::new("invalid");
        drop(state);
        assert_eq!(
            received
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .connect_timeout_seconds,
            Some(42)
        );
    }

    #[test]
    fn shutdown_persists_both_timeouts_when_a_draft_value_is_invalid() {
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        // A successful load with no overrides leaves both timeout fields None;
        // save_settings requires them to be Some before it writes anything.
        state.settings.connect_timeout_seconds = None;
        state.settings.query_timeout_seconds = None;
        state.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
        state.connect_timeout = TextEdit::new("not a number");
        drop(state);
        let settings = received.lock().unwrap().clone().unwrap();
        // The invalid draft falls back to the effective value instead of
        // collapsing the whole final save. Both fields stay persistable.
        assert_eq!(settings.connect_timeout_seconds, Some(10));
        assert_eq!(settings.query_timeout_seconds, Some(60));
        assert_eq!(settings.default_timestamp_mode, TimestampDisplayMode::Utc);
    }

    #[test]
    fn successful_load_keeps_the_shutdown_writer_armed() {
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        assert!(state.accept_load(generation, Ok::<_, String>(AppSettings::default())));
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
        assert!(state.shutdown_save.is_some());
        drop(state);
        assert!(received.lock().unwrap().is_some());
    }

    #[test]
    fn failed_load_after_success_disarms_the_shutdown_writer() {
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        let mut loaded = AppSettings::default();
        loaded.connect_timeout_seconds = Some(47);
        assert!(state.accept_load(generation, Ok::<_, String>(loaded)));
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
        assert!(state.shutdown_save.is_some());

        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        assert!(
            state.shutdown_save.is_none(),
            "a new load must take the stale writer"
        );
        assert!(state.accept_load(generation, Err("settings store unreadable")));
        assert!(state.shutdown_save.is_none());
        assert!(state.autosave_wake_after(1.0).is_none());
        drop(state);
        assert!(
            received.lock().unwrap().is_none(),
            "a failed load must not write on quit"
        );
    }

    #[test]
    fn unavailable_and_refused_loads_disarm_the_shutdown_writer() {
        for unavailable in [true, false] {
            let received = Arc::new(Mutex::new(None));
            let capture = received.clone();
            let mut state = SettingsViewState::default();
            let SettingsAction::Load { generation } = state.begin_load() else {
                unreachable!()
            };
            assert!(state.accept_load(generation, Ok::<_, String>(AppSettings::default())));
            state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));
            assert!(state.shutdown_save.is_some());

            if unavailable {
                state.fail_load_unavailable();
                assert!(state.load_failed);
            } else {
                assert!(!state.accept_load(generation, Ok::<_, String>(AppSettings::default())));
            }
            assert!(state.shutdown_save.is_none());
            drop(state);
            assert!(
                received.lock().unwrap().is_none(),
                "a {} load must not write on quit",
                if unavailable {
                    "unavailable"
                } else {
                    "refused"
                }
            );
        }
    }

    #[test]
    fn invalid_timeout_draft_after_success_leaves_no_wake_and_no_stale_shutdown_write() {
        let received = Arc::new(Mutex::new(None));
        let capture = received.clone();
        let mut state = SettingsViewState::default();
        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        assert!(state.accept_load(generation, Ok::<_, String>(AppSettings::default())));
        state.install_shutdown_save(move |settings| *capture.lock().unwrap() = Some(settings));

        state.connect_timeout.text = "abc".into();
        assert!(state.poll_autosave(1.0).is_none());
        assert_eq!(
            state.autosave_wake_after(1.0),
            Some(std::time::Duration::from_millis(200))
        );

        // A new failed load takes both the pending deadline and the writer.
        let SettingsAction::Load { generation } = state.begin_load() else {
            unreachable!()
        };
        assert!(state.accept_load(generation, Err("unreadable")));
        for now in [1.0, 1.2, 2.0, 5.0] {
            assert!(state.poll_autosave(now).is_none());
            assert!(
                state.autosave_wake_after(now).is_none(),
                "a failed load left a wake armed at {now}"
            );
        }
        drop(state);
        assert!(received.lock().unwrap().is_none());
    }

    #[test]
    fn invalid_timeout_draft_error_and_failed_save_clear_autosave_deadlines() {
        let mut state = SettingsViewState::default();
        state.observed_draft = Some(state.draft_signature());
        state.poll_autosave(1.0);
        state.connect_timeout.text = "abc".into();
        assert!(state.poll_autosave(1.1).is_none());
        assert!(state.poll_autosave(1.3).is_none());
        assert_eq!(
            state.error.as_deref(),
            Some("Connection timeout must be a whole number")
        );
        assert!(state.autosave_wake_after(1.3).is_none());
        assert!(state.autosave_wake_after(9.0).is_none());

        state.connect_timeout.text = "45".into();
        assert!(state.poll_autosave(9.1).is_none());
        assert!(state.autosave_wake_after(9.1).is_some());
        state.query_timeout.text = "xyz".into();
        assert!(state.begin_save().is_err());
        assert!(state.autosave_wake_after(9.1).is_none());
        assert!(state.autosave_wake_after(20.0).is_none());
    }
}
