//! Reusable accent preference and Rune Kit palette override.
//!
//! The host supplies the stored value at its platform boundary. Keeping the preference store
//! small and injected lets the palette logic run without reading connection or profile state.

use crate::settings::ThemeMode;
use rune::{
    theme::{hex as rune_color, srgb_decode, srgb_encode},
    Color, Cx,
};
use rune_kit::Kit;

use std::sync::atomic::{AtomicU8, Ordering};

/// Render-time theme preference. Process-wide so a second AppHandle, window or
/// worker thread resolves the same mode as the UI thread that set it.
/// 0 = System, 1 = Light, 2 = Dark.
static ACTIVE_THEME_MODE: AtomicU8 = AtomicU8::new(0);

/// Test-only serialization for writes to the process-wide mode. In test builds
/// every setter call takes this lock — including hosts outside this module —
/// so a test's write→assert window cannot be clobbered by a parallel test.
/// Release builds keep the lock-free atomic accessor unchanged.
#[cfg(test)]
pub(crate) static THEME_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn theme_mode_code(mode: ThemeMode) -> u8 {
    match mode {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    }
}

fn store_active_theme_mode(mode: ThemeMode) {
    ACTIVE_THEME_MODE.store(theme_mode_code(mode), Ordering::Release);
}

/// Keep the render-time accessor in sync with the persisted preference.
pub fn set_active_theme_mode(mode: ThemeMode) {
    #[cfg(test)]
    let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    store_active_theme_mode(mode);
}

pub fn active_theme_mode() -> ThemeMode {
    match ACTIVE_THEME_MODE.load(Ordering::Acquire) {
        1 => ThemeMode::Light,
        2 => ThemeMode::Dark,
        _ => ThemeMode::System,
    }
}

/// Resolve the concrete light/dark choice for a context and user preference.
pub fn effective_dark<C>(cx: &Cx<C>, mode: ThemeMode) -> bool {
    mode.resolve(cx.system_dark())
}

/// Unaccented kit at the effective mode. Isolated component hosts use this so
/// their rendering follows the same theme decision as the main application.
pub fn base_kit_for_cx<C>(cx: &Cx<C>) -> &'static Kit {
    rune_theme_opencode::kit(effective_dark(cx, active_theme_mode()))
}

/// Existing SwiftUI preference key. Empty and missing values mean reset to the built-in teal.
pub const ACCENT_DEFAULTS_KEY: &str = "mydbms.accentColorHex";
pub const DEFAULT_ACCENT_HEX: &str = "#0A7082";
/// Rune's preferences are separate from the production Swift application's domain.
pub const RUNE_PREFERENCE_DOMAIN: &str = "dev.mydbms.rune";

/// Storage boundary for the app-local accent preference.
///
/// The macOS adapter uses Core Foundation's app-domain preferences API for Rune's
/// UserDefaults domain. Tests and non-native callers inject an in-memory implementation.
/// Values are plain hex strings, never profile data.
pub trait AccentPreferenceStore {
    fn get_string(&self, key: &str) -> Option<String>;
    fn set_string(&mut self, key: &str, value: &str);
}

/// Small seam around Foundation so the native adapter can be verified without touching the
/// current user's preferences.
pub trait UserDefaultsAccess {
    fn string_for_key(&self, key: &str) -> Option<String>;
    fn set_string_for_key(&self, key: &str, value: &str);
}

/// Adapter used by the preference model and injectable tests.
pub struct UserDefaultsAccentStore<D> {
    defaults: D,
}

impl<D> UserDefaultsAccentStore<D> {
    pub fn new(defaults: D) -> Self {
        Self { defaults }
    }
}

impl<D: UserDefaultsAccess> AccentPreferenceStore for UserDefaultsAccentStore<D> {
    fn get_string(&self, key: &str) -> Option<String> {
        self.defaults.string_for_key(key)
    }

    fn set_string(&mut self, key: &str, value: &str) {
        self.defaults.set_string_for_key(key, value);
    }
}

#[cfg(any(target_os = "macos", test))]
pub trait AppDomainPreferences {
    fn string_for_key(&self, domain: &str, key: &str) -> Option<String>;
    fn set_string_for_key(&self, domain: &str, key: &str, value: &str);
}

/// Bind every native read and write to Rune's own preferences domain.
#[cfg(any(target_os = "macos", test))]
pub struct RuneDomainDefaults<D>(D);

#[cfg(any(target_os = "macos", test))]
impl<D: AppDomainPreferences> UserDefaultsAccess for RuneDomainDefaults<D> {
    fn string_for_key(&self, key: &str) -> Option<String> {
        self.0.string_for_key(RUNE_PREFERENCE_DOMAIN, key)
    }

    fn set_string_for_key(&self, key: &str, value: &str) {
        self.0
            .set_string_for_key(RUNE_PREFERENCE_DOMAIN, key, value);
    }
}

#[cfg(target_os = "macos")]
mod native_defaults {
    use super::AppDomainPreferences;
    use objc2_core_foundation::{
        CFPreferencesAppSynchronize, CFPreferencesCopyAppValue, CFPreferencesSetAppValue, CFString,
    };

    /// Core Foundation backend for app-domain preferences.
    #[derive(Default)]
    pub struct FoundationUserDefaults;

    impl AppDomainPreferences for FoundationUserDefaults {
        fn string_for_key(&self, domain: &str, key: &str) -> Option<String> {
            CFPreferencesCopyAppValue(&CFString::from_str(key), &CFString::from_str(domain))?
                .downcast::<CFString>()
                .ok()
                .map(|value| value.to_string())
        }

        fn set_string_for_key(&self, domain: &str, key: &str, value: &str) {
            let key = CFString::from_str(key);
            let value = CFString::from_str(value);
            let domain = CFString::from_str(domain);
            unsafe { CFPreferencesSetAppValue(&key, Some(&value), &domain) };
            CFPreferencesAppSynchronize(&domain);
        }
    }
}

#[cfg(target_os = "macos")]
pub type NativeAccentPreferenceStore =
    UserDefaultsAccentStore<RuneDomainDefaults<native_defaults::FoundationUserDefaults>>;

#[cfg(target_os = "macos")]
impl Default for NativeAccentPreferenceStore {
    fn default() -> Self {
        Self::new(RuneDomainDefaults(native_defaults::FoundationUserDefaults))
    }
}

/// A queued native preference write, or a barrier whose ack fires after all preceding writes.
#[cfg(any(target_os = "macos", test))]
enum NativeAccentMessage {
    Write(String),
    Flush(std::sync::mpsc::Sender<()>),
}

/// Processes messages in FIFO order; synchronization and disk access stay off Rune's thread.
#[cfg(any(target_os = "macos", test))]
fn run_native_accent_writer<S: AccentPreferenceStore>(
    receiver: std::sync::mpsc::Receiver<NativeAccentMessage>,
    mut store: S,
) {
    for message in receiver {
        match message {
            NativeAccentMessage::Write(value) => store.set_string(ACCENT_DEFAULTS_KEY, &value),
            // The channel is FIFO, so this ack proves every earlier write has landed.
            NativeAccentMessage::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

/// Enqueue a barrier and wait for its ack, giving up at `deadline` instead of hanging shutdown.
#[cfg(any(target_os = "macos", test))]
fn flush_accent_channel(
    sender: &std::sync::mpsc::Sender<NativeAccentMessage>,
    deadline: std::time::Duration,
) {
    let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();
    if sender.send(NativeAccentMessage::Flush(ack_tx)).is_err() {
        return;
    }
    let _ = ack_rx.recv_timeout(deadline);
}

#[cfg(target_os = "macos")]
static NATIVE_ACCENT_WRITES: std::sync::OnceLock<std::sync::mpsc::Sender<NativeAccentMessage>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn native_accent_sender() -> &'static std::sync::mpsc::Sender<NativeAccentMessage> {
    NATIVE_ACCENT_WRITES.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<NativeAccentMessage>();
        std::thread::spawn(move || {
            run_native_accent_writer(receiver, NativeAccentPreferenceStore::default());
        });
        sender
    })
}

/// Queue native writes in input order. Enqueueing never blocks Rune's thread.
#[cfg(target_os = "macos")]
pub fn enqueue_native_accent(value: String) {
    let _ = native_accent_sender().send(NativeAccentMessage::Write(value));
}

/// Wait briefly for all previously enqueued accent writes to reach native preferences.
///
/// Rune gives shutdown only ~2s before terminating, so a stuck writer must not hang the app.
#[cfg(target_os = "macos")]
pub fn flush_native_accent() {
    // Never spawn a writer at shutdown if no accent was ever changed.
    let Some(sender) = NATIVE_ACCENT_WRITES.get() else {
        return;
    };
    flush_accent_channel(sender, std::time::Duration::from_secs(2));
}

/// Accent behavior bound to an injected preference store.
pub struct AccentPreferences<S> {
    store: S,
}

impl<S: AccentPreferenceStore> AccentPreferences<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn stored_color(&self) -> Option<String> {
        self.store.get_string(ACCENT_DEFAULTS_KEY)
    }

    /// Resolve the requested colour and apply it to a cloned existing appearance kit.
    pub fn apply(&self, base: &Kit) -> Kit {
        kit_with_accent(base, self.stored_color().as_deref())
    }

    /// Store a canonical six digit RGB value. Invalid/unrepresentable input is ignored.
    pub fn set_color(&mut self, input: &str) -> bool {
        let Some(canonical) = canonical6digit_rgb(input) else {
            return false;
        };
        self.store.set_string(ACCENT_DEFAULTS_KEY, &canonical);
        true
    }

    /// Match Swift's reset action: an empty string in UserDefaults.
    pub fn reset(&mut self) {
        self.store.set_string(ACCENT_DEFAULTS_KEY, "");
    }

    pub fn into_store(self) -> S {
        self.store
    }
}

/// Parse Swift's accepted format and return uppercase `#RRGGBB`.
/// Surrounding whitespace, an optional leading `#`, and lowercase are accepted.
pub fn canonical6digit_rgb(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", digits.to_ascii_uppercase()))
}

/// Resolve a persisted value using the Swift default teal pair and its invalid/default behavior.
pub fn resolved_accent(stored_color: Option<&str>, dark: bool) -> Color {
    stored_color
        .and_then(canonical6digit_rgb)
        .as_deref()
        .and_then(rune_color)
        .unwrap_or_else(|| default_accent(dark))
}

/// Clone `base` and override only accent roles. All light/dark neutrals, status meanings,
/// geometry, type, motion, and elevation remain those of the vendor theme.
pub fn kit_with_accent(base: &Kit, stored_color: Option<&str>) -> Kit {
    let accent = resolved_accent(stored_color, base.dark);
    let solid = if stored_color.and_then(canonical6digit_rgb).is_some() {
        solid_accent(accent)
    } else {
        default_solid(base.dark)
    };
    let mut kit = base.clone();
    kit.c.bg_accent = solid;
    // Rune Submit buttons use this surface rather than bg_accent.
    kit.c.bg_icon_button_contrast = solid;
    kit.c.submit_fg = Color::WHITE;
    kit.c.submit_icon = Color::WHITE;
    // Submit's sheen is a highlight stop over the fill; a transparent stop leaves it flat.
    kit.c.submit_highlight = Color::TRANSPARENT;
    kit.c.text_accent = accent;
    kit.c.icon_accent = accent;
    kit.c.border_focus = accent;
    kit.c.border_active = accent;
    kit
}

fn default_accent(dark: bool) -> Color {
    // Swift Theme's cached adaptive teal pair: #0A7082 light / #4AC9DB dark.
    rune_color(if dark { "#4AC9DB" } else { DEFAULT_ACCENT_HEX }).expect("built-in RGB")
}

fn default_solid(dark: bool) -> Color {
    // Swift Theme.defaultAccentSolidNSValue: #0A6B7D light / #0F6B80 dark.
    rune_color(if dark { "#0F6B80" } else { "#0A6B7D" }).expect("built-in RGB")
}

/// Swift's derived solid fill algorithm: repeatedly multiply each sRGB channel by 0.9 until
/// white text clears WCAG 2.x AA, preserving the original hue and alpha=1.
pub fn solid_accent(accent: Color) -> Color {
    let mut rgb = [accent.r, accent.g, accent.b].map(srgb_encode);
    for _ in 0..100 {
        if contrast_with_white(rgb) >= 4.5 {
            break;
        }
        rgb.iter_mut().for_each(|channel| *channel *= 0.9);
    }
    Color {
        r: srgb_decode(rgb[0]),
        g: srgb_decode(rgb[1]),
        b: srgb_decode(rgb[2]),
        a: 1.0,
    }
}

/// WCAG contrast ratio of an sRGB colour, using its linear-light channels.
pub fn white_contrast_ratio(color: Color) -> f64 {
    let luminance =
        0.2126 * f64::from(color.r) + 0.7152 * f64::from(color.g) + 0.0722 * f64::from(color.b);
    1.05 / (luminance + 0.05)
}

fn contrast_with_white(rgb: [f32; 3]) -> f64 {
    let [r, g, b] = rgb.map(|c| f64::from(srgb_decode(c)));
    1.05 / (0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemoryStore(HashMap<String, String>);
    impl AccentPreferenceStore for MemoryStore {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: &str) {
            self.0.insert(key.into(), value.into());
        }
    }

    #[derive(Default, Clone)]
    struct FakeDefaults(std::rc::Rc<std::cell::RefCell<HashMap<String, String>>>);
    impl UserDefaultsAccess for FakeDefaults {
        fn string_for_key(&self, key: &str) -> Option<String> {
            self.0.borrow().get(key).cloned()
        }
        fn set_string_for_key(&self, key: &str, value: &str) {
            self.0.borrow_mut().insert(key.into(), value.into());
        }
    }

    #[derive(Default, Clone)]
    struct FakeDomainDefaults(std::rc::Rc<std::cell::RefCell<HashMap<(String, String), String>>>);

    impl AppDomainPreferences for FakeDomainDefaults {
        fn string_for_key(&self, domain: &str, key: &str) -> Option<String> {
            self.0.borrow().get(&(domain.into(), key.into())).cloned()
        }

        fn set_string_for_key(&self, domain: &str, key: &str, value: &str) {
            self.0
                .borrow_mut()
                .insert((domain.into(), key.into()), value.into());
        }
    }

    #[test]
    fn theme_mode_resolution_selects_the_kit_darkness() {
        for system_dark in [false, true] {
            assert_eq!(ThemeMode::System.resolve(system_dark), system_dark);
            assert!(!rune_theme_opencode::kit(ThemeMode::Light.resolve(system_dark)).dark);
            assert!(rune_theme_opencode::kit(ThemeMode::Dark.resolve(system_dark)).dark);
        }
    }

    #[test]
    fn active_theme_mode_accessor_defaults_to_system_and_tracks_updates() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        store_active_theme_mode(ThemeMode::System);
        assert_eq!(active_theme_mode(), ThemeMode::System);
        store_active_theme_mode(ThemeMode::Dark);
        assert_eq!(active_theme_mode(), ThemeMode::Dark);
        store_active_theme_mode(ThemeMode::Light);
        assert_eq!(active_theme_mode(), ThemeMode::Light);
        store_active_theme_mode(ThemeMode::System);
        assert_eq!(active_theme_mode(), ThemeMode::System);
    }

    #[test]
    fn active_theme_mode_is_process_wide_across_threads() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        store_active_theme_mode(ThemeMode::System);
        std::thread::spawn(|| store_active_theme_mode(ThemeMode::Dark))
            .join()
            .unwrap();
        assert_eq!(active_theme_mode(), ThemeMode::Dark);

        std::thread::spawn(|| {
            assert_eq!(active_theme_mode(), ThemeMode::Dark);
        })
        .join()
        .unwrap();
        store_active_theme_mode(ThemeMode::System);
    }

    #[test]
    fn native_domain_adapter_never_reads_or_writes_swift_preferences() {
        let backend = FakeDomainDefaults::default();
        let swift_domain = "dev.mydbms.prototype";
        backend.set_string_for_key(swift_domain, ACCENT_DEFAULTS_KEY, "#112233");
        let mut preferences = AccentPreferences::new(UserDefaultsAccentStore::new(
            RuneDomainDefaults(backend.clone()),
        ));
        assert_eq!(RUNE_PREFERENCE_DOMAIN, "dev.mydbms.rune");
        assert_eq!(preferences.stored_color(), None);
        assert!(preferences.set_color("#abcdef"));
        assert_eq!(preferences.stored_color().as_deref(), Some("#ABCDEF"));
        preferences.reset();
        assert_eq!(preferences.stored_color().as_deref(), Some(""));
        assert_eq!(
            backend
                .string_for_key(swift_domain, ACCENT_DEFAULTS_KEY)
                .as_deref(),
            Some("#112233")
        );
        assert_eq!(
            backend
                .string_for_key(RUNE_PREFERENCE_DOMAIN, ACCENT_DEFAULTS_KEY)
                .as_deref(),
            Some("")
        );
    }

    #[test]
    fn defaults_adapter_uses_existing_key_and_canonicalizes_and_resets() {
        let access = FakeDefaults::default();
        let mut preferences = AccentPreferences::new(UserDefaultsAccentStore::new(access.clone()));
        assert_eq!(ACCENT_DEFAULTS_KEY, "mydbms.accentColorHex");
        assert_eq!(preferences.stored_color(), None);
        assert!(preferences.set_color("  0a7082 "));
        assert_eq!(
            access.string_for_key(ACCENT_DEFAULTS_KEY).as_deref(),
            Some("#0A7082")
        );
        assert!(!preferences.set_color("#FFF"));
        preferences.reset();
        assert_eq!(preferences.stored_color().as_deref(), Some(""));
    }

    #[test]
    fn canonicalizes_swift_golden_rgb_inputs() {
        for hex in [
            "#0A7082", "#4AC9DB", "#FFFFFF", "#000000", "#FFFF00", "#1A73E8", "#D93025",
        ] {
            assert_eq!(canonical6digit_rgb(hex).as_deref(), Some(hex));
        }
        assert_eq!(canonical6digit_rgb("0a7082").as_deref(), Some("#0A7082"));
        assert_eq!(
            canonical6digit_rgb("  #0A7082  ").as_deref(),
            Some("#0A7082")
        );
    }

    #[test]
    fn rejects_swift_golden_invalid_inputs() {
        for hex in [
            "",
            "   ",
            "#",
            "#FFF",
            "#FFFF",
            "#FFFFFF00",
            "GGGGGG",
            "#GGGGGG",
            "red",
            "#0A708",
            "#0A70822",
        ] {
            assert_eq!(canonical6digit_rgb(hex), None, "{hex:?}");
        }
    }

    #[test]
    fn unset_empty_and_invalid_use_adaptive_teal_and_solid_default() {
        let light = kit_with_accent(&rune_theme_opencode::kit(false), None);
        let empty = kit_with_accent(&rune_theme_opencode::kit(false), Some(""));
        let invalid = kit_with_accent(&rune_theme_opencode::kit(false), Some("not-a-color"));
        assert_eq!(light.c.text_accent, rune_color("#0a7082").unwrap());
        assert_eq!(empty.c.bg_accent, rune_color("#0a6b7d").unwrap());
        assert_eq!(empty.c.bg_accent, invalid.c.bg_accent);
        assert_eq!(resolved_accent(None, true), rune_color("#4ac9db").unwrap());
        assert_eq!(default_solid(true), rune_color("#0f6b80").unwrap());
        assert!(white_contrast_ratio(empty.c.bg_accent) >= 4.5);
        assert!(white_contrast_ratio(default_solid(true)) >= 4.5);
    }

    #[test]
    fn custom_swift_golden_fills_clear_white_contrast() {
        for hex in [
            "#0A7082", "#4AC9DB", "#1A73E8", "#D93025", "#34A853", "#FFFF00", "#FFFFFF", "#F5F5F5",
        ] {
            let accent = resolved_accent(Some(hex), false);
            let fill = solid_accent(accent);
            assert!(
                white_contrast_ratio(fill) >= 4.5,
                "{hex} => {}",
                white_contrast_ratio(fill)
            );
        }
    }

    #[test]
    fn override_changes_accent_roles_only_and_reset_restores_default() {
        let base = rune_theme_opencode::kit(false);
        let customized = kit_with_accent(base, Some("#FFFF00"));
        assert_eq!(customized.c.bg_icon_button_contrast, customized.c.bg_accent);
        assert!(white_contrast_ratio(customized.c.bg_icon_button_contrast) >= 4.5);
        assert_eq!(customized.c.submit_fg, Color::WHITE);
        assert_eq!(customized.c.page, base.c.page);
        assert_eq!(customized.c.bg_base, base.c.bg_base);
        assert_eq!(
            (
                customized.c.success.bg,
                customized.c.success.fg,
                customized.c.success.border,
                customized.c.success.icon
            ),
            (
                base.c.success.bg,
                base.c.success.fg,
                base.c.success.border,
                base.c.success.icon
            ),
        );
        assert_eq!(
            (
                customized.c.warning.bg,
                customized.c.warning.fg,
                customized.c.warning.border,
                customized.c.warning.icon
            ),
            (
                base.c.warning.bg,
                base.c.warning.fg,
                base.c.warning.border,
                base.c.warning.icon
            ),
        );
        assert_eq!(
            (
                customized.c.danger.bg,
                customized.c.danger.fg,
                customized.c.danger.border,
                customized.c.danger.icon
            ),
            (
                base.c.danger.bg,
                base.c.danger.fg,
                base.c.danger.border,
                base.c.danger.icon
            ),
        );
        assert_eq!(customized.c.text_accent, rune_color("#ffff00").unwrap());
        assert_eq!(customized.c.border_active, customized.c.border_focus);
        assert!(white_contrast_ratio(customized.c.bg_accent) >= 4.5);

        let mut prefs = AccentPreferences::new(MemoryStore::default());
        assert!(prefs.set_color("  0a7082 "));
        assert_eq!(prefs.stored_color().as_deref(), Some("#0A7082"));
        assert!(!prefs.set_color("#FFF"));
        prefs.reset();
        assert_eq!(prefs.stored_color().as_deref(), Some(""));
        assert_eq!(
            prefs.apply(base).c.text_accent,
            rune_color("#0a7082").unwrap()
        );
    }

    #[derive(Clone, Default)]
    struct SharedStore(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
    impl AccentPreferenceStore for SharedStore {
        fn get_string(&self, _key: &str) -> Option<String> {
            None
        }
        fn set_string(&mut self, _key: &str, value: &str) {
            self.0.lock().unwrap().push(value.to_owned());
        }
    }

    #[test]
    fn accent_flush_ack_follows_all_queued_writes() {
        let (tx, rx) = std::sync::mpsc::channel::<NativeAccentMessage>();
        let seen = SharedStore::default();
        let store = seen.clone();
        std::thread::spawn(move || run_native_accent_writer(rx, store));
        tx.send(NativeAccentMessage::Write("#111111".into()))
            .unwrap();
        tx.send(NativeAccentMessage::Write("#222222".into()))
            .unwrap();

        let started = std::time::Instant::now();
        flush_accent_channel(&tx, std::time::Duration::from_secs(2));

        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(*seen.0.lock().unwrap(), ["#111111", "#222222"]);
    }

    thread_local! {
        static THEME_OBSERVATIONS: std::cell::RefCell<Vec<(bool, bool, bool)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn theme_probe(_: &(), cx: &mut Cx<()>) -> rune::El {
        THEME_OBSERVATIONS.with(|observed| {
            observed.borrow_mut().push((
                effective_dark(cx, ThemeMode::System),
                effective_dark(cx, ThemeMode::Light),
                base_kit_for_cx(cx).dark,
            ));
        });
        rune::text("theme")
    }

    #[test]
    fn render_time_helpers_follow_the_active_mode_and_system_setting() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        THEME_OBSERVATIONS.with(|observed| observed.borrow_mut().clear());

        for (mode, expected_system) in [
            (ThemeMode::System, true),
            (ThemeMode::Light, false),
            (ThemeMode::Dark, true),
        ] {
            store_active_theme_mode(mode);
            let mut runtime = rune::Runtime::new(
                (),
                theme_probe,
                (100.0, 100.0),
                rune::Env::new(expected_system, 1.0),
            );
            runtime.frame(0.0);
            let (system, light, kit_dark) =
                THEME_OBSERVATIONS.with(|observed| observed.borrow().last().copied().unwrap());
            assert_eq!(system, expected_system);
            assert!(!light);
            assert_eq!(kit_dark, mode.resolve(expected_system));
        }
        store_active_theme_mode(ThemeMode::System);
    }

    #[test]
    fn accent_preferences_return_the_injected_store_and_flush_a_dead_channel() {
        let mut preferences = AccentPreferences::new(MemoryStore::default());
        assert!(preferences.set_color("#123456"));
        assert_eq!(
            preferences
                .into_store()
                .0
                .get(ACCENT_DEFAULTS_KEY)
                .map(String::as_str),
            Some("#123456")
        );

        let (sender, receiver) = std::sync::mpsc::channel::<NativeAccentMessage>();
        drop(receiver);
        flush_accent_channel(&sender, std::time::Duration::from_millis(10));
    }

    #[test]
    fn accent_flush_gives_up_when_worker_never_acks() {
        let (tx, rx) = std::sync::mpsc::channel::<NativeAccentMessage>();
        // Keep the receiver alive but never run a worker, so no Flush ack is sent.
        let _receiver = rx;
        let short = std::time::Duration::from_millis(200);
        let started = std::time::Instant::now();
        flush_accent_channel(&tx, short);
        let waited = started.elapsed();
        assert!(
            waited >= short,
            "flush returned before the deadline: {waited:?}"
        );
        assert!(
            waited < std::time::Duration::from_secs(2),
            "flush hung: {waited:?}"
        );
    }
}
