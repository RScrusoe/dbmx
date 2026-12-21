//! Rune presentation for creating and editing a MyDBMS connection profile.
//!
//! The host owns the state instance and executes emitted actions on its worker
//! threads. This module validates and prepares typed FFI inputs only; it never
//! opens a connection or persists a profile itself.

use my_dbms_ffi::{
    ConnectionProfileInput, ConnectionProfileRecord, ProfileAccessMode as FfiAccessMode,
    ProfileEngine as FfiEngine, ProfileTlsMode as FfiTlsMode,
};
use rune::{col, el, row, spacer, text, Color, El, Key, ScrollSpec, TextEdit, Tx};
use rune_kit::{
    Button, ButtonVariant, Field, Kit, RadioGroup, RadioItem, Select, SelectAppearance, TextInput,
    Tooltip,
};

use crate::connection_import::parse_url_form;
use crate::profile_form::{
    ProfileAccessMode, ProfileEngine, ProfileEnvironment, ProfileForm, ProfileTlsMode,
};

/// A D1 test failure must not read as a MySQL failure, matching Swift's
/// redacted connection-test error. Keep this verbatim for parity.
const D1_TEST_CONNECTION_FAILED_MESSAGE: &str =
    "Cloudflare D1 could not connect. Check the D1 database name and that wrangler is installed and logged in.";

/// Rune-only color tag palette. Tags are stored per profile in the app state
/// (never on the shared UniFFI `ConnectionProfile` record) and decorate the tab
/// strip and title bar so prod/preprod are obvious at a glance.
pub const COLOR_TAG_LABELS: [&str; 9] = [
    "None", "Red", "Orange", "Yellow", "Green", "Blue", "Purple", "Pink", "Gray",
];
const COLOR_TAG_TOKENS: [&str; 8] = [
    "red", "orange", "yellow", "green", "blue", "purple", "pink", "gray",
];
const CONTROL_WIDTH: f32 = 360.0;
#[allow(dead_code)] // wiring API: tab strip reads swatches via color_tag
const COLOR_TAG_HEX: [&str; 8] = [
    "#E5484D", "#F76B15", "#F5D90A", "#30A46C", "#0090FF", "#8E4EC6", "#D6409F", "#8B8D98",
];

/// Stable label for a stored token (or "None" when untagged/unknown).
pub fn color_tag_label(token: Option<&str>) -> &'static str {
    token
        .and_then(|token| {
            COLOR_TAG_TOKENS
                .iter()
                .position(|candidate| *candidate == token)
        })
        .map_or("None", |index| COLOR_TAG_LABELS[index + 1])
}

/// Resolve a selector label into a stored token: `None` means no tag, an
/// unrecognized label yields `None` from the outer option.
pub fn color_tag_token(label: &str) -> Option<Option<&'static str>> {
    COLOR_TAG_LABELS
        .iter()
        .position(|candidate| *candidate == label)
        .map(|index| {
            if index == 0 {
                None
            } else {
                Some(COLOR_TAG_TOKENS[index - 1])
            }
        })
}

/// Hex swatch for a stored token, for decorating tabs and the title bar.
#[allow(dead_code)] // wiring API: consumed by the tab strip in main.rs / tabs_view.rs
pub fn color_tag(token: &str) -> Option<&'static str> {
    COLOR_TAG_TOKENS
        .iter()
        .position(|candidate| *candidate == token)
        .map(|index| COLOR_TAG_HEX[index])
}

/// Human-readable tag name for tooltips and accessibility labels.
#[allow(dead_code)] // wiring API: consumed by the tab strip for accessibility labels
pub fn color_tag_name(token: &str) -> &'static str {
    color_tag_label(Some(token))
}

/// Badge copy and color for a persisted environment token. Returns `None` for
/// unset or unknown tokens so no badge is rendered.
pub fn environment_badge(token: &str) -> Option<(&'static str, &'static str)> {
    let environment = ProfileEnvironment::from_token(Some(token));
    let text = environment.badge()?;
    let color = match environment {
        ProfileEnvironment::Dev => "#0090FF",
        ProfileEnvironment::Staging => "#F5A623",
        ProfileEnvironment::Production => "#E5484D",
        ProfileEnvironment::Unset => return None,
    };
    Some((text, color))
}

/// Short, engine-neutral, redacted messages produced by the host completion
/// handler. They contain no identifiers or paths. Most pass through D1
/// redaction unchanged; connection and timeout copy is deliberately rewritten
/// for D1 tests so a real failure never reads as a MySQL failure.
pub mod profile_error_message {
    pub const INVALID_PROFILE: &str = "The connection profile is invalid.";
    pub const SAVED_PASSWORD_UNAVAILABLE: &str =
        "The saved password for this profile is unavailable.";
    pub const CONNECTION_FAILED: &str = "Connection failed.";
    pub const TIMED_OUT: &str = "Connection timed out.";
    pub const DEFAULT_DATABASE_UNVERIFIABLE: &str =
        "The connection succeeded, but the default database could not be verified.";
    pub const PERSISTENCE: &str = "The saved connection state could not be read.";
    pub const INITIALIZATION: &str = "The embedded database explorer could not initialize.";
    pub const INVALID_TIMEOUT: &str = "The connection timeout must be between 1 and 600 seconds.";
    pub const OPERATION: &str = "The connection test could not be completed.";
    pub const TEST_FAILED: &str = "Connection test failed.";
    pub const SAVE_FAILED: &str = "Profile could not be saved.";

    /// Distinct host copy that passes through D1 redaction unchanged. The
    /// generic test fallback and the connection/timeout copy are deliberately
    /// absent so a real D1 test failure still reaches `finish` and gets the
    /// D1-specific message.
    pub const PASS_THROUGH: &[&str] = &[
        INVALID_PROFILE,
        SAVED_PASSWORD_UNAVAILABLE,
        DEFAULT_DATABASE_UNVERIFIABLE,
        PERSISTENCE,
        INITIALIZATION,
        INVALID_TIMEOUT,
        OPERATION,
        SAVE_FAILED,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileEditorAction {
    Cancel,
    Test,
    Save,
}

/// Redacted status suitable for rendering. Never put credentials in a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileEditorStatus {
    Idle,
    Working {
        action: ProfileEditorAction,
        generation: u64,
    },
    Succeeded(String),
    Failed(String),
}

/// Rune text-edit buffers kept alongside the pure validated profile model.
/// `sync_form` is called before actions and after each edit so validation and
/// emitted FFI inputs always reflect the visible controls.
pub struct ProfileEditorState {
    pub form: ProfileForm,
    pub status: ProfileEditorStatus,
    pub validation_error: Option<String>,
    pub generation: u64,
    pub name: TextEdit,
    pub host: TextEdit,
    pub port: TextEdit,
    pub username: TextEdit,
    pub password: TextEdit,
    pub default_database: TextEdit,
    pub folder: TextEdit,
    pub d1_account_id: TextEdit,
    pub engine_select_open: bool,
    pub tls_select_open: bool,
    /// Rune-only color tag for this profile, loaded from and saved to the
    /// dedicated app-state repository (never the shared profile record).
    pub color_tag: Option<String>,
    pub color_select_open: bool,
    /// Display-only environment label, persisted through the same Rune-only
    /// keyed store as color tags. Never changes the explicit access mode.
    pub environment: ProfileEnvironment,
    pub environment_select_open: bool,
    /// Inline DB-URL import field. A successful import replaces this draft with
    /// a prefilled copy for review; it never saves or connects on its own.
    pub url_import_open: bool,
    pub url_import_text: TextEdit,
    /// Whether the disabled Save button's tooltip is hovered open.
    pub save_hint_open: bool,
}

impl Default for ProfileEditorState {
    fn default() -> Self {
        Self::new(ProfileForm::default())
    }
}

impl ProfileEditorState {
    /// Start an edit from a saved record. Credentials are deliberately blank:
    /// an empty password plus `replace_saved_password = false` retains the
    /// credential already owned by the engine.
    pub fn from_saved_profile(profile: &ConnectionProfileRecord) -> Self {
        let form = ProfileForm {
            id: Some(profile.id.clone()),
            name: profile.name.clone(),
            host: profile.host.clone(),
            port: profile.port.to_string(),
            username: profile.username.clone(),
            password: String::new(),
            replace_saved_password: false,
            access_mode: match profile.access_mode {
                FfiAccessMode::ReadOnly => ProfileAccessMode::ReadOnly,
                FfiAccessMode::ReadWrite => ProfileAccessMode::ReadWrite,
            },
            tls_mode: match profile.tls_mode {
                FfiTlsMode::Disabled => ProfileTlsMode::Disabled,
                FfiTlsMode::Preferred => ProfileTlsMode::Preferred,
                FfiTlsMode::Required => ProfileTlsMode::Required,
            },
            default_database: profile.default_database.clone().unwrap_or_default(),
            folder: profile.folder.clone().unwrap_or_default(),
            engine: match profile.engine {
                FfiEngine::MySql => ProfileEngine::MySql,
                FfiEngine::D1 => ProfileEngine::D1,
            },
            d1_account_id: profile.d1_account_id.clone().unwrap_or_default(),
        };
        Self::new(form)
    }

    /// Start a new profile by copying a saved one: fresh identity and name, but
    /// no copied secret. The saved host and settings stay available for review.
    pub fn from_duplicated_profile(profile: &ConnectionProfileRecord) -> Self {
        let mut editor = Self::from_saved_profile(profile);
        editor.form.id = None;
        editor.form.name = format!("{} copy", profile.name);
        editor.name = TextEdit::new(editor.form.name.clone());
        editor.focus_primary();
        // The duplicate has no stored credential yet, so its (blank) password
        // field is authoritative. Retaining a saved password would make the
        // first save fail with ProfileNotFound.
        editor.form.replace_saved_password = true;
        editor
    }

    pub fn new(form: ProfileForm) -> Self {
        let mut editor = Self {
            name: TextEdit::new(form.name.clone()),
            host: TextEdit::new(form.host.clone()),
            port: TextEdit::new(form.port.clone()),
            username: TextEdit::new(form.username.clone()),
            password: TextEdit::new(form.password.clone()),
            default_database: TextEdit::new(form.default_database.clone()),
            folder: TextEdit::new(form.folder.clone()),
            d1_account_id: TextEdit::new(form.d1_account_id.clone()),
            form,
            status: ProfileEditorStatus::Idle,
            validation_error: None,
            generation: 0,
            engine_select_open: false,
            tls_select_open: false,
            color_tag: None,
            color_select_open: false,
            environment: ProfileEnvironment::Unset,
            environment_select_open: false,
            url_import_open: false,
            url_import_text: TextEdit::new(""),
            save_hint_open: false,
        };
        editor.focus_primary();
        editor
    }

    /// The modal's primary field: the profile name.
    pub fn focus_primary(&mut self) {
        self.name.focused = true;
    }

    /// Set when opening the editor from a saved profile with an existing tag.
    #[allow(dead_code)] // wiring API: the host loads/saves tags around profile edits
    pub fn set_color_tag(&mut self, tag: Option<String>) {
        self.color_tag = tag.filter(|tag| COLOR_TAG_TOKENS.iter().any(|token| *token == tag));
    }

    pub fn color_tag(&self) -> Option<&str> {
        self.color_tag.as_deref()
    }

    /// Load a persisted display-only label when opening a saved profile.
    #[allow(dead_code)] // wiring API: main.rs loads the label from the engine
    pub fn set_environment(&mut self, environment: ProfileEnvironment) {
        self.environment = environment;
    }

    pub fn environment(&self) -> ProfileEnvironment {
        self.environment
    }

    /// Token to persist, or `None` when the user chose `Unset`.
    #[allow(dead_code)] // wiring API: main.rs saves/clears the token after profile save
    pub fn environment_token(&self) -> Option<&'static str> {
        self.environment.token()
    }

    pub fn sync_form(&mut self) {
        self.form.name.clone_from(&self.name.text);
        self.form.host.clone_from(&self.host.text);
        self.form.port.clone_from(&self.port.text);
        self.form.username.clone_from(&self.username.text);
        self.form.password.clone_from(&self.password.text);
        self.form
            .default_database
            .clone_from(&self.default_database.text);
        self.form.folder.clone_from(&self.folder.text);
        self.form.d1_account_id.clone_from(&self.d1_account_id.text);
        // An empty password preserves an existing saved credential. Typing a
        // replacement opts into replacing it; clearing is an explicit action.
        if !self.form.password.is_empty() {
            self.form.replace_saved_password = true;
        }
    }

    /// Clear test feedback and invalidate in-flight work when the draft changes. Save mode
    /// disables the controls, but this also protects programmatic edits.
    pub fn draft_changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.validation_error = None;
        self.status = ProfileEditorStatus::Idle;
    }

    pub fn sync_form_after_edit(&mut self) {
        self.sync_form();
        self.draft_changed();
    }

    /// Prepare an FFI input after validation. New IDs are supplied by the host
    /// so identity policy remains with the app shell.
    pub fn input(
        &mut self,
        new_profile_id: impl FnOnce() -> String,
    ) -> Result<ConnectionProfileInput, String> {
        self.sync_form();
        self.form.validate()?;
        let form = &self.form;
        Ok(ConnectionProfileInput {
            id: form.id.clone().unwrap_or_else(new_profile_id),
            name: form.name.clone(),
            host: form.host.clone(),
            port: form.port.parse::<u16>().unwrap_or(match form.engine {
                ProfileEngine::D1 => 3306,
                ProfileEngine::MySql => 0,
            }),
            username: form.username.clone(),
            password: form.password.clone(),
            replace_saved_password: form.replace_saved_password,
            access_mode: match form.access_mode {
                ProfileAccessMode::ReadOnly => FfiAccessMode::ReadOnly,
                ProfileAccessMode::ReadWrite => FfiAccessMode::ReadWrite,
            },
            tls_mode: match form.tls_mode {
                ProfileTlsMode::Disabled => FfiTlsMode::Disabled,
                ProfileTlsMode::Preferred => FfiTlsMode::Preferred,
                ProfileTlsMode::Required => FfiTlsMode::Required,
            },
            default_database: optional_value(&form.default_database),
            folder: optional_value(&form.folder),
            engine: match form.engine {
                ProfileEngine::MySql => FfiEngine::MySql,
                ProfileEngine::D1 => FfiEngine::D1,
            },
            d1_account_id: optional_value(&form.d1_account_id),
        })
    }

    pub fn begin(&mut self, action: ProfileEditorAction) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.validation_error = None;
        self.status = ProfileEditorStatus::Working {
            action,
            generation: self.generation,
        };
        self.generation
    }

    /// Async completions are accepted only for the currently active request.
    pub fn finish(&mut self, generation: u64, result: Result<String, String>) -> bool {
        if !matches!(self.status, ProfileEditorStatus::Working { generation: active, .. } if active == generation)
            || self.generation != generation
        {
            return false;
        }
        let action = match &self.status {
            ProfileEditorStatus::Working { action, .. } => *action,
            _ => return false,
        };
        self.status = match result {
            Ok(message) => ProfileEditorStatus::Succeeded(message),
            Err(message) => ProfileEditorStatus::Failed(match (action, self.form.engine) {
                (ProfileEditorAction::Test, ProfileEngine::D1)
                    if !profile_error_message::PASS_THROUGH.contains(&message.as_str()) =>
                {
                    D1_TEST_CONNECTION_FAILED_MESSAGE.into()
                }
                _ => message,
            }),
        };
        true
    }

    pub fn clear_saved_password(&mut self) {
        self.password.replace_text("");
        self.form.password.clear();
        self.form.replace_saved_password = true;
        self.draft_changed();
    }

    /// Parse the pasted DB URL into a fresh, prefilled draft. Invalid or
    /// unsupported URLs are reported through the existing status line and
    /// leave the current draft untouched. Credentials are redacted by the
    /// importer's error mapping before they reach this status.
    pub fn import_url_draft(&mut self) -> bool {
        let text = self.url_import_text.text.clone();
        match parse_url_form(&text) {
            Ok(form) => {
                *self = Self::new(form);
                true
            }
            Err(error) => {
                self.status = ProfileEditorStatus::Failed(error.to_string());
                false
            }
        }
    }
}

/// Host integration contract. The app owns threading and invokes `finish`
/// through its state update when a worker completes. For Test, route inputs
/// with replace_saved_password = true to test_draft_connection; route false
/// to ExplorerEngine::test_connection so Rust loads the retained credential.
/// Save uses ExplorerEngine::save_profile. No action here calls FFI.
pub trait ProfileEditorHost: 'static {
    fn profile_editor(&self) -> &ProfileEditorState;
    fn profile_editor_mut(&mut self) -> &mut ProfileEditorState;
    fn new_profile_id(&mut self) -> String;
    fn dispatch_profile_editor_action(
        &mut self,
        action: ProfileEditorAction,
        input: Option<ConnectionProfileInput>,
        generation: u64,
        tx: &mut Tx,
    );
    /// Called when the modal asks to dismiss (Escape or a click outside). The
    /// app drops the editor; a test host can ignore it.
    fn dismiss_profile_editor(&mut self) {}
}

/// Build the complete interactive editor. The parent supplies its Rune state;
/// action callbacks only emit commands, never perform blocking engine work.
pub fn view<S: ProfileEditorHost>(state: &S, kit: &Kit, layer: &mut Vec<El>) -> El {
    let editor = state.profile_editor();
    let form = &editor.form;
    let error = editor.validation_error.as_deref();
    let name_invalid = error == Some("Enter a profile name.");
    let host_invalid = error == Some("Enter a MySQL host.");
    let port_invalid = error == Some("Enter a valid port.");
    let database_invalid = error == Some("Enter the D1 database name.");
    let saving = matches!(
        editor.status,
        ProfileEditorStatus::Working {
            action: ProfileEditorAction::Save,
            ..
        }
    );
    let mut body = col().gap(12.0).items_start().w_full();
    body = body.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text("Connection profile")
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            )
            .child(spacer())
            .child(
                Button::new("Import from DB URL")
                    .variant(ButtonVariant::Ghost)
                    .help("Paste a mysql:// URL to prefill this form for review")
                    .disabled(saving)
                    .on_press(|s: &mut S| {
                        let editor = s.profile_editor_mut();
                        editor.url_import_open = !editor.url_import_open;
                        editor.status = ProfileEditorStatus::Idle;
                    })
                    .build(kit),
            ),
    );
    if editor.url_import_open {
        let url_input = TextInput::new(&editor.url_import_text)
            .label("MySQL connection URL")
            .placeholder("mysql://user:password@host:3306/database")
            .width(Some(CONTROL_WIDTH))
            .disabled(saving)
            .on_edit(|s: &mut S| &mut s.profile_editor_mut().url_import_text)
            .on_key(|s: &mut S, event, _| match event.key {
                Key::Enter => {
                    s.profile_editor_mut().import_url_draft();
                    true
                }
                Key::Escape => {
                    s.profile_editor_mut().url_import_open = false;
                    true
                }
                _ => false,
            })
            .build(kit);
        body = body.child(field("Connection URL", url_input, None, kit));
        body = body.child(
            row().gap(8.0).child(
                Button::new("Import")
                    .variant(ButtonVariant::Neutral)
                    .disabled(saving)
                    .on_press(|s: &mut S| {
                        s.profile_editor_mut().import_url_draft();
                    })
                    .build(kit),
            ),
        );
    }
    body = body.child(section_heading("Profile", kit));
    let name_field = field_with_error(
        "Name",
        input(
            &editor.name,
            "Profile name",
            name_invalid,
            saving,
            kit,
            |s: &mut S| &mut s.profile_editor_mut().name,
        )
        .key("profile-name-input"),
        None,
        name_invalid.then_some("Enter a profile name."),
        kit,
    );
    let color_field = field(
        "Color tag",
        Select::new("profile-color-tag", &COLOR_TAG_LABELS)
            .current(Some(color_tag_label(editor.color_tag())))
            .appearance(SelectAppearance::Field)
            .width(CONTROL_WIDTH)
            .disabled(saving)
            .label("Tab color tag")
            .open(editor.color_select_open)
            .on_toggle(|s: &mut S| {
                let editor = s.profile_editor_mut();
                editor.color_select_open = !editor.color_select_open;
            })
            .on_close(|s: &mut S| s.profile_editor_mut().color_select_open = false)
            .on_choose(|s: &mut S, value, _| {
                let editor = s.profile_editor_mut();
                if let Some(token) = color_tag_token(value) {
                    editor.color_tag = token.map(str::to_owned);
                }
                editor.color_select_open = false;
                editor.draft_changed();
            })
            .build(kit, layer)
            .w_full(),
        Some("Makes this connection's tabs easy to spot (for example prod vs preprod)."),
        kit,
    );
    body = body.child(pair(name_field, color_field));
    body = body.child(field(
        "Environment",
        Select::new("profile-environment", &ProfileEnvironment::LABELS)
            .current(Some(editor.environment().label()))
            .appearance(SelectAppearance::Field)
            .width(CONTROL_WIDTH)
            .disabled(saving)
            .label("Environment label")
            .open(editor.environment_select_open)
            .on_toggle(|s: &mut S| {
                let editor = s.profile_editor_mut();
                editor.environment_select_open = !editor.environment_select_open;
            })
            .on_close(|s: &mut S| s.profile_editor_mut().environment_select_open = false)
            .on_choose(|s: &mut S, value, _| {
                let editor = s.profile_editor_mut();
                if let Some(index) = ProfileEnvironment::LABELS
                    .iter()
                    .position(|label| *label == value)
                {
                    editor.environment = match index {
                        1 => ProfileEnvironment::Dev,
                        2 => ProfileEnvironment::Staging,
                        3 => ProfileEnvironment::Production,
                        _ => ProfileEnvironment::Unset,
                    };
                }
                editor.environment_select_open = false;
                editor.draft_changed();
            })
            .build(kit, layer)
            .w_full(),
        Some("A visual label only. It does not change access permissions."),
        kit,
    ));
    body = body.child(divider(kit));
    body = body.child(section_heading("Server", kit));
    let engine_field = field(
        "Engine",
        Select::new("profile-engine", &["MySQL", "Cloudflare D1"])
            .current(Some(match form.engine {
                ProfileEngine::MySql => "MySQL",
                ProfileEngine::D1 => "Cloudflare D1",
            }))
            .appearance(SelectAppearance::Field)
            .width(CONTROL_WIDTH)
            .disabled(saving)
            .label("Database engine")
            .open(editor.engine_select_open)
            .on_toggle(|s: &mut S| {
                let editor = s.profile_editor_mut();
                editor.engine_select_open = !editor.engine_select_open;
            })
            .on_close(|s: &mut S| s.profile_editor_mut().engine_select_open = false)
            .on_choose(|s: &mut S, value, _| {
                let editor = s.profile_editor_mut();
                editor.form.engine = if value == "Cloudflare D1" {
                    ProfileEngine::D1
                } else {
                    ProfileEngine::MySql
                };
                editor.engine_select_open = false;
                editor.draft_changed();
            })
            .build(kit, layer)
            .w_full(),
        None,
        kit,
    );

    if form.engine == ProfileEngine::MySql {
        let tls_field = field(
            "TLS",
            Select::new("profile-tls", &["Preferred", "Required", "Disabled"])
                .current(Some(match form.tls_mode {
                    ProfileTlsMode::Preferred => "Preferred",
                    ProfileTlsMode::Required => "Required",
                    ProfileTlsMode::Disabled => "Disabled",
                }))
                .appearance(SelectAppearance::Field)
                .width(CONTROL_WIDTH)
                .disabled(saving)
                .label("TLS mode")
                .open(editor.tls_select_open)
                .on_toggle(|s: &mut S| {
                    let editor = s.profile_editor_mut();
                    editor.tls_select_open = !editor.tls_select_open;
                })
                .on_close(|s: &mut S| s.profile_editor_mut().tls_select_open = false)
                .on_choose(|s: &mut S, value, _| {
                    let editor = s.profile_editor_mut();
                    editor.form.tls_mode = match value {
                        "Required" => ProfileTlsMode::Required,
                        "Disabled" => ProfileTlsMode::Disabled,
                        _ => ProfileTlsMode::Preferred,
                    };
                    editor.tls_select_open = false;
                    editor.draft_changed();
                })
                .build(kit, layer)
                .w_full(),
            None,
            kit,
        );
        body = body.child(pair(engine_field, tls_field));
        let host_field = field_with_error(
            "Host",
            input(
                &editor.host,
                "db.example.com",
                host_invalid,
                saving,
                kit,
                |s: &mut S| &mut s.profile_editor_mut().host,
            ),
            None,
            host_invalid.then_some("Enter a MySQL host."),
            kit,
        );
        let port_field = field_with_error(
            "Port",
            input(
                &editor.port,
                "3306",
                port_invalid,
                saving,
                kit,
                |s: &mut S| &mut s.profile_editor_mut().port,
            ),
            None,
            port_invalid.then_some("Enter a valid port."),
            kit,
        );
        body = body.child(pair(host_field, port_field));
        body = body.child(divider(kit));
        body = body.child(section_heading("Credentials", kit));
        let username_field = field(
            "Username (optional)",
            input(
                &editor.username,
                "Optional",
                false,
                saving,
                kit,
                |s: &mut S| &mut s.profile_editor_mut().username,
            ),
            None,
            kit,
        );
        let password_placeholder = if form.id.is_some() {
            "New password (optional)"
        } else {
            "Password (optional)"
        };
        let password_input = TextInput::new(&editor.password)
            .label("Password")
            .placeholder(password_placeholder)
            .secure()
            .width(None)
            .disabled(saving)
            .on_edit(|s: &mut S| &mut s.profile_editor_mut().password)
            .on_change(|s: &mut S, _| s.profile_editor_mut().sync_form_after_edit())
            .invalid(false)
            .build(kit);
        let password_field = field(
            "Password",
            password_input,
            Some(if form.id.is_some() && !form.replace_saved_password {
                "Leave blank to keep the saved password."
            } else {
                ""
            }),
            kit,
        );
        body = body.child(pair(username_field, password_field));
        if form.id.is_some() {
            body = body.child(
                row().gap(8.0).child(spacer().w(88.0).h(1.0)).child(
                    Button::new("Clear saved password")
                        .variant(ButtonVariant::Ghost)
                        .disabled(saving)
                        .on_press(|s: &mut S| s.profile_editor_mut().clear_saved_password())
                        .build(kit),
                ),
            );
        }
        body = body.child(field(
            "Database (optional)",
            input(
                &editor.default_database,
                "Optional",
                false,
                saving,
                kit,
                |s: &mut S| &mut s.profile_editor_mut().default_database,
            ),
            None,
            kit,
        ));
    } else {
        body = body.child(engine_field);
        body = body.child(divider(kit));
        body = body.child(section_heading("Credentials", kit));
        body = body.child(field_with_error(
            "D1 database",
            input(
                &editor.default_database,
                "Database name",
                database_invalid,
                saving,
                kit,
                |s: &mut S| &mut s.profile_editor_mut().default_database,
            ),
            None,
            database_invalid.then_some("Enter the D1 database name."),
            kit,
        ));
        body = body.child(field(
            "Account ID (optional)",
            input(
                &editor.d1_account_id,
                "Optional",
                false,
                saving,
                kit,
                |s: &mut S| &mut s.profile_editor_mut().d1_account_id,
            ),
            None,
            kit,
        ));
        body = body.child(
            text("Uses your local Wrangler login. MyDBMS does not store a D1 token. Read-write mode edits cells and rows with SQL shown for confirmation first.")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        );
    }
    body = body.child(divider(kit));
    body = body.child(section_heading("Organization", kit));
    body = body.child(field(
        "Folder (optional)",
        input(
            &editor.folder,
            "Optional",
            false,
            saving,
            kit,
            |s: &mut S| &mut s.profile_editor_mut().folder,
        ),
        None,
        kit,
    ));
    let readonly = form.access_mode == ProfileAccessMode::ReadOnly;
    let access = RadioGroup::new()
        .label("Access")
        .description(
            "Read-only blocks writes in the client. Server privileges remain authoritative.",
        )
        .item(
            RadioItem::new("Read only", readonly)
                .description("Browse data without editing.")
                .disabled(saving)
                .on_select(|s: &mut S| {
                    let editor = s.profile_editor_mut();
                    editor.form.access_mode = ProfileAccessMode::ReadOnly;
                    editor.draft_changed();
                }),
        )
        .item(
            RadioItem::new("Read/write", !readonly)
                .description("Writes allowed by this profile, subject to server privileges.")
                .disabled(saving)
                .on_select(|s: &mut S| {
                    let editor = s.profile_editor_mut();
                    editor.form.access_mode = ProfileAccessMode::ReadWrite;
                    editor.draft_changed();
                }),
        )
        .build(kit);
    body = body.child(access);
    let enabled = !matches!(editor.status, ProfileEditorStatus::Working { .. });
    let missing = form.validation_message();
    let save_blocked = missing.as_deref();
    let test_button = Button::new("Test connection")
        .icon(&rune_theme_opencode::icons::FLASK)
        .variant(ButtonVariant::Neutral)
        .disabled(!enabled)
        .on_press_tx(|s: &mut S, tx| dispatch(s, ProfileEditorAction::Test, tx))
        .build(kit);
    let cancel_button = Button::new("Cancel")
        .variant(ButtonVariant::Neutral)
        .disabled(saving)
        .on_press_tx(cancel::<S>)
        .build(kit);
    let save = Button::new("Save")
        .variant(ButtonVariant::Contrast)
        .disabled(!enabled || save_blocked.is_some())
        .on_press_tx(|s: &mut S, tx| dispatch(s, ProfileEditorAction::Save, tx));
    // A disabled Save must not keep the check icon that claims the form is ready.
    let save = if enabled && save_blocked.is_none() {
        save.icon(&rune_theme_opencode::icons::CHECK)
    } else {
        save
    };
    let save_button = save
        .build(kit)
        // Contrast's sheen has no kit colour hook; transparent stops leave the fill flat.
        .gradient(Color::TRANSPARENT, Color::TRANSPARENT);
    // Return saves only while Save can actually run: a disabled default would
    // swallow Return with a validation error instead.
    let save_button = if enabled && save_blocked.is_none() {
        save_button.default_button()
    } else {
        save_button
    };
    // A disabled Save says why: the tooltip names the first missing field.
    let save_button = Tooltip::new("profile-save-tooltip")
        .trigger(save_button.on_hover_change(|s: &mut S, inside, _| {
            s.profile_editor_mut().save_hint_open = inside;
        }))
        .text(kit, save_blocked.unwrap_or("Save this profile."))
        .open(save_blocked.is_some() && editor.save_hint_open)
        .build(kit, layer);
    let actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(test_button)
        .child(cancel_button)
        .child(spacer())
        .child(save_button);
    let mut footer = col().gap(8.0).w_full().pt(12.0);
    footer = footer.child(divider(kit));
    // Field validation renders under its field; the footer only carries
    // messages that have no field to sit in, plus save/test outcomes.
    let field_owns_error = name_invalid || host_invalid || port_invalid || database_invalid;
    if let Some(message) = editor
        .validation_error
        .as_ref()
        .filter(|_| !field_owns_error)
    {
        footer = footer.child(
            text(message.clone())
                .key("profile-validation-error")
                .font(kit.ty.small)
                .color(kit.c.danger.fg),
        );
    }
    footer = footer.child(actions);
    if let Some(message) = status_message(&editor.status) {
        footer = footer.child(text(message).font(kit.ty.small).color(match editor.status {
            ProfileEditorStatus::Failed(_) => kit.c.danger.fg,
            _ => kit.c.text_muted,
        }));
    }
    // The shadows fade in as the field list scrolls past its top edge or still
    // has content below its bottom edge; latest-wins live values keep the
    // scroll itself free of view runs.
    let shadow_opacity = rune::Live::new(0.0f32);
    let fade_opacity = rune::Live::new(0.0f32);
    let shadow_follow = shadow_opacity.clone();
    let fade_follow = fade_opacity.clone();
    let scroll = body
        .key("profile-editor-fields")
        .grow(1.0)
        .min_h(0.0)
        .on_scroll_offset(move |at: rune::ScrollPos| {
            shadow_follow.set((at.offset[1] / 8.0).clamp(0.0, 1.0));
            fade_follow.set(((at.max[1] - at.offset[1]) / 8.0).clamp(0.0, 1.0));
        })
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let fields = col()
        .key("profile-editor-fields-area")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(scroll)
        .child(
            el().key("profile-editor-scroll-shadow")
                .absolute(0.0, 0.0)
                .w_full()
                .h(1.0)
                .shadow(4.0, 10.0, kit.c.scrim.alpha(0.45))
                .live_opacity(&shadow_opacity),
        )
        .child(
            el().key("profile-editor-scroll-fade")
                .pin(Some(0.0), None, Some(0.0), Some(0.0))
                .h(1.0)
                .shadow(-4.0, 10.0, kit.c.scrim.alpha(0.45))
                .live_opacity(&fade_opacity),
        );
    let panel = col()
        .key("profile-editor-panel")
        .role("dialog")
        .label("Connection")
        .w(620.0)
        .max_w(720.0)
        .h_full()
        .max_h(700.0)
        .min_h(0.0)
        .gap(12.0)
        .padding(18.0)
        .fill(kit.c.bg_base)
        .radius(kit.radius.lg)
        .modal(false, |s: &mut S| s.dismiss_profile_editor())
        .child(fields)
        .child(footer);
    col()
        .w_full()
        .h_full()
        .child(
            el().key("profile-editor-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(kit.c.scrim)
                .a11y_hidden(),
        )
        .child(
            el().key("profile-editor-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(16.0)
                .center()
                .child(panel),
        )
}

fn cancel<S: ProfileEditorHost>(state: &mut S, tx: &mut Tx) {
    let generation = state
        .profile_editor_mut()
        .begin(ProfileEditorAction::Cancel);
    state.dispatch_profile_editor_action(ProfileEditorAction::Cancel, None, generation, tx);
}

fn dispatch<S: ProfileEditorHost>(state: &mut S, action: ProfileEditorAction, tx: &mut Tx) {
    let id = state.new_profile_id();
    let editor = state.profile_editor_mut();
    let input = match editor.input(|| id) {
        Ok(input) => Some(input),
        Err(message) => {
            editor.validation_error = Some(message);
            return;
        }
    };
    let generation = editor.begin(action);
    state.dispatch_profile_editor_action(action, input, generation, tx);
}

fn status_message(status: &ProfileEditorStatus) -> Option<String> {
    match status {
        ProfileEditorStatus::Idle => None,
        ProfileEditorStatus::Working { action, .. } => Some(
            match action {
                ProfileEditorAction::Cancel => "Closing editor…",
                ProfileEditorAction::Test => "Testing connection…",
                ProfileEditorAction::Save => "Saving profile…",
            }
            .into(),
        ),
        ProfileEditorStatus::Succeeded(message) | ProfileEditorStatus::Failed(message) => {
            Some(message.clone())
        }
    }
}

fn optional_value(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_owned())
}

fn input<S: ProfileEditorHost>(
    edit: &TextEdit,
    placeholder: &str,
    invalid: bool,
    disabled: bool,
    kit: &Kit,
    bind: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
) -> El {
    TextInput::new(edit)
        .placeholder(placeholder)
        .width(None)
        .invalid(invalid)
        .disabled(disabled)
        .on_edit(bind)
        .on_change(|s: &mut S, _| s.profile_editor_mut().sync_form_after_edit())
        // Return is the dialog's default action (Save), like AppKit's default
        // button. dispatch() validates first, so an incomplete form only shows
        // its validation message and never saves.
        .on_submit(|s: &mut S, tx: &mut Tx| dispatch(s, ProfileEditorAction::Save, tx))
        .build(kit)
}

/// Two fields side by side in an equal two-column row.
fn pair(left: El, right: El) -> El {
    row()
        .w_full()
        .gap(12.0)
        .equal_columns(2)
        .child(left)
        .child(right)
}

fn divider(kit: &Kit) -> El {
    el().h(1.0).w_full().fill(kit.c.border_muted)
}

fn section_heading(title: &str, kit: &Kit) -> El {
    text(title)
        .role("heading")
        .level(2)
        .font(kit.ty.small)
        .color(kit.c.text_muted)
}

fn field(label: &str, control: El, suffix: Option<&str>, kit: &Kit) -> El {
    let mut field = Field::new().label(label).control(control);
    if let Some(suffix) = suffix.filter(|s| !s.is_empty()) {
        field = field.suffix(suffix);
    }
    field.build(kit)
}

/// A field whose validation message renders inside the field group, directly
/// under the control it complains about.
fn field_with_error(
    label: &str,
    control: El,
    suffix: Option<&str>,
    error: Option<&str>,
    kit: &Kit,
) -> El {
    let control = match error {
        Some(message) => col().gap(4.0).w_full().items_start().child(control).child(
            text(message)
                .key("profile-validation-error")
                .font(kit.ty.small)
                .color(kit.c.danger.fg),
        ),
        None => control,
    };
    field(label, control, suffix, kit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_tag_helpers_round_trip_and_reject_unknown() {
        assert_eq!(color_tag_label(None), "None");
        assert_eq!(color_tag_label(Some("prod")), "None");
        assert_eq!(color_tag_label(Some("red")), "Red");
        assert_eq!(color_tag_token("None"), Some(None));
        assert_eq!(color_tag_token("Green"), Some(Some("green")));
        assert_eq!(color_tag_token("chartreuse"), None);
        assert!(color_tag("blue").is_some());
        assert_eq!(color_tag("not-a-color"), None);
        assert_eq!(color_tag_name("purple"), "Purple");

        let mut editor = ProfileEditorState::default();
        assert_eq!(editor.color_tag(), None);
        editor.set_color_tag(Some("gray".into()));
        assert_eq!(editor.color_tag(), Some("gray"));
        editor.set_color_tag(Some("invalid".into()));
        assert_eq!(editor.color_tag(), None, "unknown tokens are dropped");
    }

    #[test]
    fn environment_selector_persists_token_without_touching_access_mode() {
        let mut editor = ProfileEditorState::default();
        assert_eq!(editor.environment(), ProfileEnvironment::Unset);
        assert_eq!(editor.environment_token(), None);
        let access_mode = editor.form.access_mode;

        editor.set_environment(ProfileEnvironment::Production);
        assert_eq!(editor.environment_token(), Some("production"));
        assert_eq!(
            environment_badge("production").map(|(text, _)| text),
            Some("PROD")
        );
        assert_eq!(
            editor.form.access_mode, access_mode,
            "label is display only"
        );

        editor.set_environment(ProfileEnvironment::Unset);
        assert_eq!(editor.environment_token(), None);
        assert_eq!(editor.form.access_mode, access_mode);
        assert_eq!(environment_badge("unset"), None);
        assert_eq!(environment_badge("unknown"), None);
        assert_eq!(environment_badge("dev").map(|(text, _)| text), Some("DEV"));
        assert_eq!(
            environment_badge("staging").map(|(text, _)| text),
            Some("STAGE")
        );
    }

    #[test]
    fn validation_feedback_stays_visible_with_actions_and_test_status() {
        use rune::{Cx, Env, Runtime};

        struct Host(ProfileEditorState);
        impl ProfileEditorHost for Host {
            fn profile_editor(&self) -> &ProfileEditorState {
                &self.0
            }
            fn profile_editor_mut(&mut self) -> &mut ProfileEditorState {
                &mut self.0
            }
            fn new_profile_id(&mut self) -> String {
                "test".into()
            }
            fn dispatch_profile_editor_action(
                &mut self,
                _: ProfileEditorAction,
                _: Option<ConnectionProfileInput>,
                _: u64,
                _: &mut Tx,
            ) {
            }
        }
        fn render(host: &Host, cx: &mut Cx<Host>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            let mut overlays = Vec::new();
            let mut root = col()
                .w_full()
                .h_full()
                .child(view(host, &kit, &mut overlays));
            for overlay in overlays {
                root = root.child(overlay);
            }
            root
        }
        for size in [(620.0, 538.0), (980.0, 718.0)] {
            let mut editor = ProfileEditorState::default();
            editor.validation_error = Some("Enter a profile name.".into());
            editor.status = ProfileEditorStatus::Failed("Connection failed".into());
            let mut rt = Runtime::new(Host(editor), render, size, Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            for (key, label) in [
                (Some("profile-validation-error"), "Enter a profile name."),
                (None, "Test connection"),
                (None, "Connection failed"),
            ] {
                let element = elements
                    .iter()
                    .find(|e| {
                        if let Some(key) = key {
                            e.key.as_deref() == Some(key)
                        } else {
                            e.text.as_deref() == Some(label)
                        }
                    })
                    .expect(label);
                let r = element.rect;
                assert!(
                    r[1] >= 0.0 && r[1] + r[3] <= size.1,
                    "{label} outside {size:?}: {r:?}"
                );
            }
            let name_group = elements
                .iter()
                .find(|e| e.role == "group" && e.label.as_deref() == Some("Name"))
                .expect("Name field group")
                .rect;
            let message = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("profile-validation-error"))
                .expect("name validation message")
                .rect;
            assert!(
                message[1] >= name_group[1]
                    && message[1] + message[3] <= name_group[1] + name_group[3] + 1.0,
                "validation message {message:?} must sit inside the Name field group {name_group:?}"
            );
        }
    }

    #[test]
    fn d1_test_failure_names_cloudflare_d1_and_wrangler() {
        let mut editor = ProfileEditorState::new(ProfileForm {
            engine: ProfileEngine::D1,
            ..ProfileForm::default()
        });
        let generation = editor.begin(ProfileEditorAction::Test);
        assert!(editor.finish(generation, Err("Connection test failed.".into())));
        match &editor.status {
            ProfileEditorStatus::Failed(message) => {
                assert!(message.contains("Cloudflare D1"), "{message}");
                assert!(message.contains("wrangler"), "{message}");
                assert!(!message.contains("MySQL"), "{message}");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn d1_distinct_test_errors_pass_through_without_engine_leakage() {
        for message in [
            profile_error_message::DEFAULT_DATABASE_UNVERIFIABLE,
            profile_error_message::SAVED_PASSWORD_UNAVAILABLE,
            profile_error_message::INVALID_TIMEOUT,
            profile_error_message::OPERATION,
        ] {
            let mut editor = ProfileEditorState::new(ProfileForm {
                engine: ProfileEngine::D1,
                ..ProfileForm::default()
            });
            let generation = editor.begin(ProfileEditorAction::Test);
            assert!(editor.finish(generation, Err(message.into())));
            match &editor.status {
                ProfileEditorStatus::Failed(actual) => {
                    assert_eq!(actual, message, "distinct copy must pass through for D1");
                    assert!(!actual.contains("MySQL"), "engine name leaked: {actual}");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
    }

    #[test]
    fn d1_real_host_connection_and_timeout_failures_get_d1_message() {
        for message in [
            profile_error_message::CONNECTION_FAILED,
            profile_error_message::TIMED_OUT,
        ] {
            let mut editor = ProfileEditorState::new(ProfileForm {
                engine: ProfileEngine::D1,
                ..ProfileForm::default()
            });
            let generation = editor.begin(ProfileEditorAction::Test);
            assert!(editor.finish(generation, Err(message.into())));
            match &editor.status {
                ProfileEditorStatus::Failed(actual) => {
                    assert_eq!(actual, D1_TEST_CONNECTION_FAILED_MESSAGE);
                    assert!(actual.contains("Cloudflare D1"), "{actual}");
                    assert!(actual.contains("wrangler"), "{actual}");
                    assert!(!actual.contains("MySQL"), "{actual}");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
    }

    #[test]
    fn d1_test_failure_still_redacts_foreign_engine_names() {
        let mut editor = ProfileEditorState::new(ProfileForm {
            engine: ProfileEngine::D1,
            ..ProfileForm::default()
        });
        let generation = editor.begin(ProfileEditorAction::Test);
        assert!(editor.finish(
            generation,
            Err("MySQL could not establish a connection.".into())
        ));
        match &editor.status {
            ProfileEditorStatus::Failed(message) => {
                assert_eq!(message, D1_TEST_CONNECTION_FAILED_MESSAGE);
                assert!(message.contains("Cloudflare D1"), "{message}");
                assert!(!message.contains("MySQL"), "{message}");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn mysql_test_failure_keeps_the_host_message() {
        for message in [
            "Connection test failed.",
            profile_error_message::CONNECTION_FAILED,
            profile_error_message::TIMED_OUT,
        ] {
            let mut editor = ProfileEditorState::default();
            let generation = editor.begin(ProfileEditorAction::Test);
            assert!(editor.finish(generation, Err(message.into())));
            match &editor.status {
                ProfileEditorStatus::Failed(actual) => assert_eq!(actual, message),
                other => panic!("unexpected: {other:?}"),
            }
        }
    }

    #[test]
    fn d1_save_failure_is_not_rewritten_as_a_connection_failure() {
        let mut editor = ProfileEditorState::new(ProfileForm {
            engine: ProfileEngine::D1,
            ..ProfileForm::default()
        });
        let generation = editor.begin(ProfileEditorAction::Save);
        assert!(editor.finish(generation, Err("Profile could not be saved.".into())));
        match &editor.status {
            ProfileEditorStatus::Failed(message) => {
                assert_eq!(message, "Profile could not be saved.")
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn maps_valid_mysql_profile_to_ffi_input_and_keeps_saved_credential() {
        let form = ProfileForm {
            id: Some("profile-1".into()),
            name: "Local".into(),
            host: "127.0.0.1".into(),
            username: "reader".into(),
            replace_saved_password: false,
            access_mode: ProfileAccessMode::ReadOnly,
            default_database: " tenant ".into(),
            folder: " local ".into(),
            ..ProfileForm::default()
        };
        let mut editor = ProfileEditorState::new(form);
        let input = editor.input(|| "new-id".into()).unwrap();
        assert_eq!(input.id, "profile-1");
        assert_eq!(input.port, 3306);
        assert_eq!(input.default_database.as_deref(), Some(" tenant "));
        assert_eq!(input.folder.as_deref(), Some(" local "));
        assert!(!input.replace_saved_password);
        assert!(input.password.is_empty());
    }

    #[test]
    fn saved_profile_starts_with_blank_password_and_retains_saved_credential() {
        let profile = ConnectionProfileRecord {
            id: "saved-id".into(),
            name: "Saved".into(),
            host: "db.example.test".into(),
            port: 3307,
            username: "reader".into(),
            access_mode: FfiAccessMode::ReadOnly,
            tls_mode: FfiTlsMode::Required,
            default_database: Some("tenant".into()),
            folder: Some("Ops".into()),
            engine: FfiEngine::MySql,
            d1_account_id: None,
        };
        let mut editor = ProfileEditorState::from_saved_profile(&profile);
        let input = editor
            .input(|| unreachable!("saved records have an ID"))
            .unwrap();
        assert_eq!(input.id, "saved-id");
        assert_eq!(input.password, "");
        assert!(!input.replace_saved_password);
        assert_eq!(input.port, 3307);
        assert_eq!(input.tls_mode, FfiTlsMode::Required);
        assert_eq!(input.folder.as_deref(), Some("Ops"));
    }

    #[test]
    fn duplicated_profile_gets_a_fresh_id_and_no_copied_password() {
        let profile = ConnectionProfileRecord {
            id: "source-id".into(),
            name: "Production".into(),
            host: "db.example.test".into(),
            port: 3307,
            username: "reader".into(),
            access_mode: FfiAccessMode::ReadWrite,
            tls_mode: FfiTlsMode::Required,
            default_database: Some("tenant".into()),
            folder: Some("Ops".into()),
            engine: FfiEngine::MySql,
            d1_account_id: Some("acct".into()),
        };
        let mut editor = ProfileEditorState::from_duplicated_profile(&profile);
        assert_eq!(editor.form.id, None);
        assert_eq!(editor.form.name, "Production copy");
        assert_eq!(editor.name.text, "Production copy");
        assert_eq!(editor.form.host, "db.example.test");
        assert_eq!(editor.form.port, "3307");
        assert_eq!(editor.form.folder, "Ops");
        assert_eq!(editor.form.engine, ProfileEngine::MySql);
        assert_eq!(editor.form.access_mode, ProfileAccessMode::ReadWrite);
        assert_eq!(editor.form.tls_mode, ProfileTlsMode::Required);
        assert_eq!(editor.form.default_database, "tenant");
        assert_eq!(editor.form.d1_account_id, "acct");
        assert!(editor.form.password.is_empty());
        assert!(editor.password.text.is_empty());
        assert!(
            editor.form.replace_saved_password,
            "a new duplicate has no saved credential to retain"
        );

        let input = editor.input(|| "generated".into()).unwrap();
        assert_eq!(input.id, "generated");
        assert_ne!(input.id, profile.id);
        assert!(input.password.is_empty());
        assert!(input.replace_saved_password);
    }

    #[test]
    fn duplicated_profile_saves_as_a_new_profile_and_keeps_the_source() {
        use my_dbms_ffi::ExplorerEngine;

        let directory =
            std::env::temp_dir().join(format!("mydbms-duplicate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let engine = ExplorerEngine::open(
            directory
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .unwrap();
        let source = engine
            .save_profile(ConnectionProfileInput {
                id: "source".into(),
                name: "Production".into(),
                host: "db.example.test".into(),
                port: 3306,
                username: "reader".into(),
                password: "secret".into(),
                replace_saved_password: true,
                access_mode: FfiAccessMode::ReadWrite,
                tls_mode: FfiTlsMode::Required,
                default_database: Some("tenant".into()),
                folder: Some("Ops".into()),
                engine: FfiEngine::MySql,
                d1_account_id: None,
            })
            .unwrap();

        let mut editor = ProfileEditorState::from_duplicated_profile(&source);
        let saved = engine
            .save_profile(editor.input(|| "duplicate".into()).unwrap())
            .expect("a duplicate saves with a blank password");
        assert_eq!(saved.id, "duplicate");
        assert_eq!(saved.name, "Production copy");
        assert_eq!(saved.folder.as_deref(), Some("Ops"));
        assert_eq!(saved.access_mode, FfiAccessMode::ReadWrite);
        assert_eq!(saved.tls_mode, FfiTlsMode::Required);

        let profiles = engine.list_profiles().unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(
            profiles
                .iter()
                .find(|profile| profile.id == "source")
                .unwrap(),
            &source,
            "the source profile is unchanged"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn maps_d1_without_mysql_transport_fields() {
        let form = ProfileForm {
            name: "Prod".into(),
            engine: ProfileEngine::D1,
            default_database: "prod".into(),
            port: "not-a-port".into(),
            d1_account_id: "acct".into(),
            ..ProfileForm::default()
        };
        let mut editor = ProfileEditorState::new(form);
        let input = editor.input(|| "generated".into()).unwrap();
        assert_eq!(input.id, "generated");
        assert_eq!(input.engine, FfiEngine::D1);
        assert_eq!(input.port, 3306);
        assert_eq!(input.d1_account_id.as_deref(), Some("acct"));

        let mut editor = ProfileEditorState::new(ProfileForm {
            name: "Prod".into(),
            engine: ProfileEngine::D1,
            default_database: "prod".into(),
            port: "443".into(),
            ..ProfileForm::default()
        });
        assert_eq!(editor.input(|| "generated".into()).unwrap().port, 443);
    }

    #[test]
    fn access_mode_switch_is_reflected_in_typed_input() {
        let mut editor = ProfileEditorState::new(ProfileForm {
            name: "x".into(),
            host: "db".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            ..ProfileForm::default()
        });
        editor.form.access_mode = ProfileAccessMode::ReadWrite;
        assert_eq!(
            editor.input(|| "id".into()).unwrap().access_mode,
            FfiAccessMode::ReadWrite
        );
    }

    #[test]
    fn stale_worker_completion_is_ignored() {
        let mut editor = ProfileEditorState::default();
        let stale = editor.begin(ProfileEditorAction::Test);
        let current = editor.begin(ProfileEditorAction::Cancel);
        assert!(!editor.finish(stale, Ok("old result".into())));
        assert!(editor.finish(current, Ok("Saved".into())));
    }

    #[test]
    fn editing_draft_clears_completed_test_feedback() {
        for result in [Ok("Connected".into()), Err("Failed".into())] {
            let mut editor = ProfileEditorState::default();
            let generation = editor.begin(ProfileEditorAction::Test);
            assert!(editor.finish(generation, result));
            editor.validation_error = Some("validation error".into());
            editor.name.replace_text("Changed");
            editor.sync_form_after_edit();
            assert_eq!(editor.form.name, "Changed");
            assert_eq!(editor.status, ProfileEditorStatus::Idle);
            assert_eq!(editor.validation_error, None);
        }
    }

    #[test]
    fn edited_draft_rejects_old_test_completions_even_after_new_test_starts() {
        for result in [Ok("old success".into()), Err("old failure".into())] {
            let mut editor = ProfileEditorState::default();
            let stale = editor.begin(ProfileEditorAction::Test);
            editor.name.replace_text("Changed");
            editor.sync_form_after_edit();
            let current = editor.begin(ProfileEditorAction::Test);
            assert!(!editor.finish(stale, result));
            assert_eq!(
                editor.status,
                ProfileEditorStatus::Working {
                    action: ProfileEditorAction::Test,
                    generation: current,
                }
            );
            assert!(editor.finish(current, Ok("current".into())));
            assert_eq!(
                editor.status,
                ProfileEditorStatus::Succeeded("current".into())
            );
        }
    }

    #[test]
    fn editing_draft_invalidates_test_result_and_reenables_actions() {
        let mut editor = ProfileEditorState::default();
        let stale = editor.begin(ProfileEditorAction::Test);
        editor.name.replace_text("Changed after test started");
        editor.sync_form_after_edit();

        assert_eq!(editor.form.name, "Changed after test started");
        assert_eq!(editor.status, ProfileEditorStatus::Idle);
        assert!(!editor.finish(stale, Ok("old result".into())));
    }

    #[test]
    fn url_import_prefills_a_fresh_draft_and_never_auto_saves() {
        let mut editor = ProfileEditorState::default();
        editor.url_import_open = true;
        editor
            .url_import_text
            .replace_text("mysql://alice:s3cr3t@db.example:3307/app");
        assert!(editor.import_url_draft());
        assert_eq!(editor.form.name, "app");
        assert_eq!(editor.form.host, "db.example");
        assert_eq!(editor.form.port, "3307");
        assert_eq!(editor.form.username, "alice");
        assert_eq!(editor.form.password, "s3cr3t");
        assert_eq!(editor.form.default_database, "app");
        assert_eq!(editor.status, ProfileEditorStatus::Idle);
        assert!(
            !editor.url_import_open,
            "a successful import closes the URL field"
        );
        assert_eq!(editor.generation, 0, "the imported draft starts unconsumed");
    }

    #[test]
    fn url_import_rejects_invalid_urls_with_redacted_status() {
        for url in [
            "mysql://alice:s3cr3t@%20:3306/app",
            "postgres://alice:s3cr3t@db.example/app",
        ] {
            let mut editor = ProfileEditorState::default();
            editor.url_import_open = true;
            editor.url_import_text.replace_text(url);
            assert!(!editor.import_url_draft(), "url: {url}");
            match &editor.status {
                ProfileEditorStatus::Failed(message) => {
                    assert!(!message.contains("s3cr3t"), "url: {url}");
                    assert!(!format!("{message:?}").contains("s3cr3t"), "url: {url}");
                }
                other => panic!("unexpected status for {url}: {other:?}"),
            }
            assert!(
                editor.url_import_open,
                "a rejected URL keeps the field open"
            );
            assert!(editor.form.name.is_empty(), "no partial draft is created");
        }
    }

    #[test]
    fn saved_profile_variants_map_every_ffi_mode_and_engine() {
        let profile = ConnectionProfileRecord {
            id: "saved".into(),
            name: "Saved".into(),
            host: "db.example.test".into(),
            port: 3307,
            username: "reader".into(),
            access_mode: FfiAccessMode::ReadWrite,
            tls_mode: FfiTlsMode::Preferred,
            default_database: Some("prod".into()),
            folder: None,
            engine: FfiEngine::D1,
            d1_account_id: Some("account".into()),
        };
        let mut editor = ProfileEditorState::from_saved_profile(&profile);
        assert_eq!(editor.form.access_mode, ProfileAccessMode::ReadWrite);
        assert_eq!(editor.form.tls_mode, ProfileTlsMode::Preferred);
        assert_eq!(editor.form.engine, ProfileEngine::D1);
        let input = editor.input(|| unreachable!("saved records keep their id"));
        let input = input.unwrap();
        assert_eq!(input.access_mode, FfiAccessMode::ReadWrite);
        assert_eq!(input.tls_mode, FfiTlsMode::Preferred);
        assert_eq!(input.engine, FfiEngine::D1);
        assert_eq!(input.d1_account_id.as_deref(), Some("account"));

        let profile = ConnectionProfileRecord {
            id: "saved".into(),
            name: "Saved".into(),
            host: "db.example.test".into(),
            port: 3307,
            username: "reader".into(),
            access_mode: FfiAccessMode::ReadOnly,
            tls_mode: FfiTlsMode::Disabled,
            default_database: None,
            folder: None,
            engine: FfiEngine::MySql,
            d1_account_id: None,
        };
        let mut editor = ProfileEditorState::from_saved_profile(&profile);
        assert_eq!(editor.form.tls_mode, ProfileTlsMode::Disabled);
        let input = editor.input(|| "unused".into()).unwrap();
        assert_eq!(input.tls_mode, FfiTlsMode::Disabled);
        assert_eq!(input.d1_account_id, None);
    }

    #[test]
    fn typing_a_password_opts_into_replacement_and_clearing_revokes_the_saved_credential() {
        let profile = ConnectionProfileRecord {
            id: "saved".into(),
            name: "Saved".into(),
            host: "db.example.test".into(),
            port: 3306,
            username: "reader".into(),
            access_mode: FfiAccessMode::ReadOnly,
            tls_mode: FfiTlsMode::Required,
            default_database: None,
            folder: None,
            engine: FfiEngine::MySql,
            d1_account_id: None,
        };
        let mut editor = ProfileEditorState::from_saved_profile(&profile);
        editor.password.replace_text("replacement");
        editor.sync_form();
        assert!(editor.form.replace_saved_password);
        assert_eq!(
            editor.input(|| "unused".into()).unwrap().password,
            "replacement"
        );

        editor.clear_saved_password();
        assert!(editor.password.text.is_empty());
        assert!(editor.form.password.is_empty());
        assert!(editor.form.replace_saved_password);
        assert_eq!(editor.status, ProfileEditorStatus::Idle);
    }

    #[test]
    fn status_copy_and_optional_values_cover_every_draft_state() {
        assert_eq!(status_message(&ProfileEditorStatus::Idle), None);
        for (action, expected) in [
            (ProfileEditorAction::Cancel, "Closing editor…"),
            (ProfileEditorAction::Test, "Testing connection…"),
            (ProfileEditorAction::Save, "Saving profile…"),
        ] {
            assert_eq!(
                status_message(&ProfileEditorStatus::Working {
                    action,
                    generation: 1,
                })
                .as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            status_message(&ProfileEditorStatus::Succeeded("ok".into())).as_deref(),
            Some("ok")
        );
        assert_eq!(
            status_message(&ProfileEditorStatus::Failed("bad".into())).as_deref(),
            Some("bad")
        );
        assert_eq!(optional_value("  "), None);
        assert_eq!(optional_value(" value "), Some(" value ".into()));

        let mut editor = ProfileEditorState::default();
        let generation = editor.generation;
        assert!(!editor.finish(generation, Ok("stale".into())));
        assert_eq!(editor.generation, generation);
    }

    #[derive(Default)]
    struct TestHost {
        editor: ProfileEditorState,
        effects: Vec<(ProfileEditorAction, Option<ConnectionProfileInput>, u64)>,
        dismissed: bool,
    }

    impl ProfileEditorHost for TestHost {
        fn profile_editor(&self) -> &ProfileEditorState {
            &self.editor
        }
        fn profile_editor_mut(&mut self) -> &mut ProfileEditorState {
            &mut self.editor
        }
        fn new_profile_id(&mut self) -> String {
            "generated-id".into()
        }
        fn dispatch_profile_editor_action(
            &mut self,
            action: ProfileEditorAction,
            input: Option<ConnectionProfileInput>,
            generation: u64,
            _: &mut Tx,
        ) {
            self.effects.push((action, input, generation));
        }
        fn dismiss_profile_editor(&mut self) {
            self.dismissed = true;
        }
    }

    fn render(host: &TestHost, cx: &mut rune::Cx<TestHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        let mut overlays = Vec::new();
        let mut root = col()
            .w_full()
            .h_full()
            .child(view(host, &kit, &mut overlays));
        for overlay in overlays {
            root = root.child(overlay);
        }
        root
    }

    fn mounted_at(editor: ProfileEditorState, size: (f32, f32)) -> rune::Runtime<TestHost> {
        let mut runtime = rune::Runtime::new(
            TestHost {
                editor,
                ..TestHost::default()
            },
            render,
            size,
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime
    }

    fn mounted(editor: ProfileEditorState) -> rune::Runtime<TestHost> {
        mounted_at(editor, (900.0, 720.0))
    }

    fn click_role_label(rt: &mut rune::Runtime<TestHost>, role: &str, label: &str) {
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| element.role == role && element.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("missing mounted {role} labeled {label}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn mounted_url_import_handles_toggle_enter_escape_and_commit() {
        let mut runtime = mounted(ProfileEditorState::default());
        click_role_label(&mut runtime, "button", "Import from DB URL");
        assert!(runtime.state.editor.url_import_open);

        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "textbox"
                    && element.label.as_deref() == Some("MySQL connection URL")
            })
            .expect("the URL textbox is mounted")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        for ch in "mysql://alice:secret@db.example:3307/app".chars() {
            runtime.key(rune::KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: rune::Mods::default(),
            });
            runtime.frame(1.0 / 240.0);
        }
        runtime.key(rune::KeyEvent {
            key: Key::Enter,
            mods: rune::Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.editor.form.name, "app");
        assert!(!runtime.state.editor.url_import_open);

        runtime.update(|state, _| state.editor.url_import_open = true);
        runtime.frame(1.0 / 60.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "textbox"
                    && element.label.as_deref() == Some("MySQL connection URL")
            })
            .expect("the URL textbox remounts")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.key(rune::KeyEvent {
            key: Key::Escape,
            mods: rune::Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(!runtime.state.editor.url_import_open);
    }

    #[test]
    fn mounted_selectors_and_radios_commit_exact_editor_values() {
        let mut runtime = mounted_at(ProfileEditorState::default(), (900.0, 1400.0));
        click_role_label(&mut runtime, "combobox", "Tab color tag");
        click_role_label(&mut runtime, "option", "Green");
        assert_eq!(runtime.state.editor.color_tag.as_deref(), Some("green"));

        click_role_label(&mut runtime, "combobox", "Environment label");
        click_role_label(&mut runtime, "option", "Production");
        assert_eq!(
            runtime.state.editor.environment,
            ProfileEnvironment::Production
        );

        click_role_label(&mut runtime, "combobox", "Database engine");
        click_role_label(&mut runtime, "option", "Cloudflare D1");
        assert_eq!(runtime.state.editor.form.engine, ProfileEngine::D1);
        assert!(runtime
            .elements()
            .iter()
            .all(|element| element.label.as_deref() != Some("Host")));

        click_role_label(&mut runtime, "combobox", "Database engine");
        click_role_label(&mut runtime, "option", "MySQL");
        click_role_label(&mut runtime, "combobox", "TLS mode");
        click_role_label(&mut runtime, "option", "Disabled");
        assert_eq!(runtime.state.editor.form.tls_mode, ProfileTlsMode::Disabled);

        runtime.wheel(450.0, 600.0, -1400.0);
        runtime.frame(1.0 / 60.0);
        click_role_label(&mut runtime, "radio", "Read/write");
        runtime.key(rune::KeyEvent {
            key: Key::Enter,
            mods: rune::Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.editor.form.access_mode,
            ProfileAccessMode::ReadWrite
        );
        click_role_label(&mut runtime, "radio", "Read only");
        runtime.key(rune::KeyEvent {
            key: Key::Enter,
            mods: rune::Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.editor.form.access_mode,
            ProfileAccessMode::ReadOnly
        );
    }

    #[test]
    fn mounted_connection_dialog_tabs_through_fields_to_the_footer() {
        use rune::{Key, KeyEvent, Mods};

        let form = ProfileForm {
            name: "Local".into(),
            host: "db.example.test".into(),
            ..ProfileForm::default()
        };
        let mut runtime = mounted(ProfileEditorState::new(form));
        let name = runtime
            .elements()
            .into_iter()
            .find(|e| {
                e.path.ends_with("/value/input") && e.label.as_deref() == Some("Profile name")
            })
            .expect("name field");
        let point = (name.rect[0] + 5.0, name.rect[1] + 5.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        let mut visited = Vec::new();
        for _ in 0..40 {
            runtime.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
            let focused = runtime
                .elements()
                .into_iter()
                .find(|e| e.focused)
                .expect("focus stays trapped inside the dialog");
            let label = focused
                .label
                .clone()
                .or(focused.text.clone())
                .unwrap_or_else(|| focused.role.to_owned());
            visited.push(label.clone());
            if label == "Save" {
                break;
            }
        }
        assert!(
            visited.len() >= 5,
            "Tab must walk the fields before the footer: {visited:?}"
        );
        assert_eq!(
            visited.last().map(String::as_str),
            Some("Save"),
            "Tab reaches the footer Save action: {visited:?}"
        );

        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        let focused = runtime.elements().into_iter().find(|e| e.focused);
        assert!(
            focused.and_then(|e| e.label).as_deref() != Some("Save"),
            "Shift-Tab moves focus backwards"
        );
    }

    #[test]
    fn mounted_connection_dialog_enter_saves_valid_and_validates_invalid() {
        use rune::{Key, KeyEvent, Mods};

        let enter = |rt: &mut rune::Runtime<TestHost>| {
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        };
        let click_field = |rt: &mut rune::Runtime<TestHost>| {
            let field = rt
                .elements()
                .into_iter()
                .find(|e| e.role == "textbox" && e.path.ends_with("/value/input"))
                .expect("a text field");
            let point = (field.rect[0] + 5.0, field.rect[1] + 5.0);
            rt.pointer_down(point.0, point.1);
            rt.pointer_up(point.0, point.1);
            rt.frame(1.0 / 60.0);
        };

        let form = ProfileForm {
            name: "Local".into(),
            host: "db.example.test".into(),
            ..ProfileForm::default()
        };
        let mut runtime = mounted(ProfileEditorState::new(form));
        click_field(&mut runtime);
        enter(&mut runtime);
        assert_eq!(runtime.state.effects.len(), 1);
        assert_eq!(runtime.state.effects[0].0, ProfileEditorAction::Save);
        assert!(runtime.state.effects[0].1.is_some());

        // An incomplete form validates instead of saving.
        let mut runtime = mounted(ProfileEditorState::default());
        click_field(&mut runtime);
        enter(&mut runtime);
        assert!(runtime.state.effects.is_empty());
        assert_eq!(
            runtime.state.editor.validation_error.as_deref(),
            Some("Enter a profile name.")
        );
    }

    #[test]
    fn mounted_connection_dialog_return_from_a_radio_presses_save_default() {
        use rune::{Key, KeyEvent, Mods};

        let form = ProfileForm {
            name: "Local".into(),
            host: "db.example.test".into(),
            ..ProfileForm::default()
        };
        let mut runtime = mounted(ProfileEditorState::new(form));
        click_role_label(&mut runtime, "radio", "Read only");
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.effects.len(), 1);
        assert_eq!(runtime.state.effects[0].0, ProfileEditorAction::Save);
    }

    #[test]
    fn mounted_connection_dialog_password_is_masked_but_editable() {
        use rune::{Key, KeyEvent, Mods};

        let form = ProfileForm {
            name: "Local".into(),
            host: "db.example.test".into(),
            ..ProfileForm::default()
        };
        let mut runtime = mounted(ProfileEditorState::new(form));
        let password = runtime
            .elements()
            .into_iter()
            .find(|e| e.path.ends_with("/value/input") && e.label.as_deref() == Some("Password"))
            .expect("password field");
        assert!(
            password.text.is_none(),
            "a secure field must never expose its value in the tree"
        );
        let point = (password.rect[0] + 5.0, password.rect[1] + 5.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        for ch in "s3cret".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
        }
        assert_eq!(runtime.state.editor.password.text, "s3cret");
        assert_eq!(runtime.state.editor.form.password.as_str(), "s3cret");
    }

    #[test]
    fn mounted_connection_dialog_escape_requests_dismissal() {
        use rune::{Key, KeyEvent, Mods};

        let mut runtime = mounted(ProfileEditorState::default());
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.dismissed, "Escape must dismiss the dialog");
    }

    #[test]
    fn disabled_save_drops_the_check_icon() {
        fn save_has_check_icon(editor: ProfileEditorState) -> bool {
            let runtime = mounted_at(editor, (900.0, 720.0));
            let elements = runtime.elements();
            let save = elements
                .iter()
                .find(|element| {
                    element.role == "button" && element.label.as_deref() == Some("Save")
                })
                .expect("Save button");
            let prefix = format!("{}/", save.path);
            elements
                .iter()
                .any(|element| element.path.starts_with(&prefix) && element.role == "icon")
        }

        assert!(
            !save_has_check_icon(ProfileEditorState::default()),
            "a disabled Save must not claim the form is ready with a check icon"
        );
        let valid = ProfileEditorState::new(ProfileForm {
            name: "Local".into(),
            host: "db.example.test".into(),
            ..ProfileForm::default()
        });
        assert!(
            save_has_check_icon(valid),
            "an enabled Save keeps its check icon"
        );
    }

    #[test]
    fn disabled_save_tooltip_names_the_missing_field() {
        let mut editor = ProfileEditorState::default();
        editor.save_hint_open = true;
        let runtime = mounted_at(editor, (900.0, 720.0));
        let elements = runtime.elements();
        let save = elements
            .iter()
            .find(|element| element.role == "button" && element.label.as_deref() == Some("Save"))
            .expect("Save button");
        assert!(
            !save.focusable,
            "Save is disabled while a required field is missing"
        );
        assert!(
            elements
                .iter()
                .any(|element| element.text.as_deref() == Some("Enter a profile name.")),
            "the Save tooltip names the missing field"
        );
    }

    #[test]
    fn mounted_actions_dispatch_valid_drafts_and_show_validation_for_invalid_ones() {
        let mut runtime = mounted(ProfileEditorState::default());
        click_role_label(&mut runtime, "button", "Test connection");
        assert!(runtime.state.effects.is_empty());
        assert_eq!(
            runtime.state.editor.validation_error.as_deref(),
            Some("Enter a profile name.")
        );

        let form = ProfileForm {
            name: "Local".into(),
            host: "db.example.test".into(),
            ..ProfileForm::default()
        };
        let mut runtime = mounted(ProfileEditorState::new(form));
        click_role_label(&mut runtime, "button", "Test connection");
        assert_eq!(runtime.state.effects.len(), 1);
        assert_eq!(runtime.state.effects[0].0, ProfileEditorAction::Test);
        assert!(runtime.state.effects[0].1.is_some());
        runtime.update(|state, _| state.editor.status = ProfileEditorStatus::Idle);
        runtime.frame(1.0 / 60.0);
        click_role_label(&mut runtime, "button", "Save");
        assert_eq!(runtime.state.effects.len(), 2);
        assert_eq!(runtime.state.effects[1].0, ProfileEditorAction::Save);
        runtime.update(|state, _| state.editor.status = ProfileEditorStatus::Idle);
        runtime.frame(1.0 / 60.0);
        click_role_label(&mut runtime, "button", "Cancel");
        assert_eq!(runtime.state.effects.len(), 3);
        assert_eq!(runtime.state.effects[2].0, ProfileEditorAction::Cancel);
        assert!(runtime.state.effects[2].1.is_none());
    }
}
