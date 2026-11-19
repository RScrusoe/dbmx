//! Import Sequel Ace/Sequel Pro connection favorites from property lists, or
//! prefill a profile from a MySQL connection URL.
//!
//! This module deliberately mirrors the native Swift importer's accepted
//! aliases, traversal, defaults, deduplication, and stable profile identity.
//! Both import paths share one profile-input mapping. Credential values are
//! never included in errors, logs, or debug output.

use std::collections::HashSet;
use std::fmt;
use std::io::Cursor;

use crate::profile_form::ProfileForm;
use my_dbms_ffi::{ConnectionProfileInput, ProfileAccessMode, ProfileEngine, ProfileTlsMode};
use plist::Value;
use sha2::{Digest, Sha256};
use unicode_segmentation::UnicodeSegmentation;

/// A fixed, redacted failure from parsing a favorites file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportError {
    /// The bytes were not a readable XML or binary property list.
    Unreadable,
    /// The property list contained no recognized connection favorites.
    NoConnections,
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unreadable => "The Sequel Ace favorites file could not be read.",
            Self::NoConnections => "No connection favorites were recognized in that file.",
        })
    }
}

impl std::error::Error for ImportError {}

/// Fixed, redacted failure from parsing a MySQL connection URL. Messages
/// never include the source URL or any credential from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UrlImportError {
    /// The scheme was not MySQL. The offending scheme is not echoed.
    UnsupportedScheme,
    /// The URL was structurally invalid. No URL content is echoed.
    Malformed,
    /// The parsed fields failed the same validation the profile form applies.
    Invalid(String),
}

impl fmt::Display for UrlImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedScheme => {
                formatter.write_str("Only mysql:// connection URLs are supported.")
            }
            Self::Malformed => formatter.write_str("That MySQL connection URL is not valid."),
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for UrlImportError {}

#[derive(Clone)]
struct Record {
    name: String,
    host: String,
    port: u16,
    username: String,
    password: String,
    database: Option<String>,
    folder: Option<String>,
    tls_mode: ProfileTlsMode,
}

const CHILD_KEYS: &[&str] = &[
    "children",
    "items",
    "favorites",
    "connections",
    "folders",
    "favoritefolders",
];

const GENERIC_FOLDERS: &[&str] = &[
    "favorites",
    "favoritefolders",
    "favoritesroot",
    "connections",
    "folders",
    "sequelacefavorites",
    "sequelprofavorites",
];

/// Parses XML or binary property-list bytes into ready-to-save profile inputs.
///
/// Errors contain only fixed text and never include property-list data.
pub fn parse(bytes: &[u8]) -> Result<Vec<ConnectionProfileInput>, ImportError> {
    let root = Value::from_reader(Cursor::new(bytes)).map_err(|_| ImportError::Unreadable)?;
    let mut seen = HashSet::new();
    let records = walk(&root, "", &mut seen);
    if records.is_empty() {
        return Err(ImportError::NoConnections);
    }

    Ok(records.into_iter().map(record_to_input).collect())
}

fn record_to_input(record: Record) -> ConnectionProfileInput {
    ConnectionProfileInput {
        id: stable_id(&record),
        name: record.name,
        host: record.host,
        port: record.port,
        username: record.username,
        password: record.password,
        replace_saved_password: true,
        access_mode: ProfileAccessMode::ReadOnly,
        tls_mode: record.tls_mode,
        default_database: record.database,
        folder: record.folder,
        engine: ProfileEngine::MySql,
        d1_account_id: None,
    }
}

/// Fields parsed from `mysql://[user[:password]@]host[:port][/database]`.
/// Deliberately has no `Debug` implementation so credentials cannot leak
/// through logging.
struct MysqlUrl {
    host: String,
    port: u16,
    username: String,
    password: String,
    database: Option<String>,
}

impl MysqlUrl {
    fn name(&self) -> String {
        self.database
            .as_deref()
            .map_or_else(|| format!("{}:{}", self.host, self.port), str::to_owned)
    }

    fn form(&self) -> ProfileForm {
        ProfileForm {
            name: self.name(),
            host: self.host.clone(),
            port: self.port.to_string(),
            username: self.username.clone(),
            password: self.password.clone(),
            default_database: self.database.clone().unwrap_or_default(),
            ..ProfileForm::default()
        }
    }

    #[allow(dead_code)] // shared plist/URL mapping contract; exercised by parse_url contract tests
    fn profile_input(&self) -> ConnectionProfileInput {
        record_to_input(Record {
            name: self.name(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            password: self.password.clone(),
            database: self.database.clone(),
            folder: None,
            tls_mode: ProfileTlsMode::Preferred,
        })
    }
}

/// Parses a MySQL URL into the same profile input the plist importer produces,
/// after applying the profile form's validation rules.
///
/// The UI imports through `parse_url_form` so a URL is always reviewed before
/// anything is saved; this input-level path remains the mapping contract with
/// the plist importer and is covered by its own tests.
#[allow(dead_code)]
pub fn parse_url(url: &str) -> Result<ConnectionProfileInput, UrlImportError> {
    let parsed = parse_mysql_url(url)?;
    let form = parsed.form();
    form.validate()
        .map_err(|message| invalid_message(message, &parsed.password))?;
    Ok(parsed.profile_input())
}

/// Same parser, returned as a prefillable editor draft.
pub fn parse_url_form(url: &str) -> Result<ProfileForm, UrlImportError> {
    let parsed = parse_mysql_url(url)?;
    let form = parsed.form();
    form.validate()
        .map_err(|message| invalid_message(message, &parsed.password))?;
    Ok(form)
}

/// Removes credential text before a validation message can reach the UI.
fn invalid_message(message: String, password: &str) -> UrlImportError {
    if password.is_empty() {
        UrlImportError::Invalid(message)
    } else {
        UrlImportError::Invalid(message.replace(password, "<redacted>"))
    }
}

fn parse_mysql_url(url: &str) -> Result<MysqlUrl, UrlImportError> {
    let trimmed = url.trim();
    let scheme_end = trimmed.find("://").ok_or(UrlImportError::Malformed)?;
    if !trimmed[..scheme_end].eq_ignore_ascii_case("mysql") {
        return Err(UrlImportError::UnsupportedScheme);
    }
    let remainder = &trimmed[scheme_end + 3..];
    if remainder.is_empty() {
        return Err(UrlImportError::Malformed);
    }
    let (authority, database) = remainder.find('/').map_or((remainder, ""), |index| {
        (&remainder[..index], &remainder[index + 1..])
    });
    if authority.is_empty()
        || authority.contains('?')
        || authority.contains('#')
        || database.contains('/')
        || database.contains('?')
        || database.contains('#')
    {
        return Err(UrlImportError::Malformed);
    }

    let (userinfo, host_port) = match authority.rfind('@') {
        Some(index) => {
            let userinfo = &authority[..index];
            if userinfo.is_empty() {
                return Err(UrlImportError::Malformed);
            }
            (Some(userinfo), &authority[index + 1..])
        }
        None => (None, authority),
    };
    let (host, port) = split_host_port(host_port)?;
    let host = percent_decode(&host).ok_or(UrlImportError::Malformed)?;
    if host.is_empty() {
        return Err(UrlImportError::Malformed);
    }

    let (username, password) = match userinfo {
        Some(info) => {
            let separator = info.find(':');
            let (user, password) =
                separator.map_or((info, ""), |index| (&info[..index], &info[index + 1..]));
            (
                percent_decode(user).ok_or(UrlImportError::Malformed)?,
                percent_decode(password).ok_or(UrlImportError::Malformed)?,
            )
        }
        None => (String::new(), String::new()),
    };
    let database = if database.is_empty() {
        None
    } else {
        let decoded = percent_decode(database).ok_or(UrlImportError::Malformed)?;
        nonempty_truncated(&decoded, 64)
    };

    Ok(MysqlUrl {
        host: truncate_graphemes(&host, 255),
        port,
        username: truncate_graphemes(&username, 256),
        password,
        database,
    })
}

fn split_host_port(host_port: &str) -> Result<(String, u16), UrlImportError> {
    let (host, port_text, bracketed) = if let Some(remainder) = host_port.strip_prefix('[') {
        let close = remainder.find(']').ok_or(UrlImportError::Malformed)?;
        let tail = &remainder[close + 1..];
        let port = if tail.is_empty() {
            ""
        } else {
            tail.strip_prefix(':').ok_or(UrlImportError::Malformed)?
        };
        (&remainder[..close], port, true)
    } else {
        match host_port.rfind(':') {
            Some(index) => (&host_port[..index], &host_port[index + 1..], false),
            None => (host_port, "", false),
        }
    };
    if host.is_empty() || (!bracketed && host.contains(':')) {
        return Err(UrlImportError::Malformed);
    }
    let port = if port_text.is_empty() {
        3306
    } else {
        port_text
            .parse::<u16>()
            .map_err(|_| UrlImportError::Malformed)?
    };
    if port == 0 {
        return Err(UrlImportError::Malformed);
    }
    Ok((host.to_owned(), port))
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes.get(index + 1).copied().and_then(hex_digit)?;
            let low = bytes.get(index + 2).copied().and_then(hex_digit)?;
            decoded.push(high << 4 | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn walk(value: &Value, inherited_folder: &str, seen: &mut HashSet<String>) -> Vec<Record> {
    if let Some(dictionary) = value.as_dictionary() {
        if let Some(record) = connection(dictionary, inherited_folder) {
            let dedupe_key = format!(
                "{}\u{1f}{}\u{1f}{}",
                record.host.to_lowercase(),
                record.port,
                record.name.to_lowercase()
            );
            if !seen.insert(dedupe_key) {
                return Vec::new();
            }

            let next_folder = record
                .folder
                .clone()
                .unwrap_or_else(|| inherited_folder.to_owned());
            let mut records = vec![record];
            for child in children(dictionary) {
                records.extend(walk(child, &next_folder, seen));
            }
            return records;
        }

        let candidate = first(
            dictionary,
            &[
                "folder",
                "folderName",
                "group",
                "groupName",
                "title",
                "name",
            ],
        );
        let normalized = normalize_folder(&candidate);
        let folder = if candidate.is_empty() || is_generic_folder(&normalized) {
            inherited_folder
        } else {
            &candidate
        };

        let mut nested_results = Vec::new();
        for (key, child) in dictionary {
            if contains_ascii_case_insensitive(CHILD_KEYS, key) {
                continue;
            }
            if child.as_dictionary().is_none() && child.as_array().is_none() {
                continue;
            }
            let normalized_key = normalize_folder(key);
            let nested_folder = if is_generic_folder(&normalized_key) {
                inherited_folder
            } else {
                key.as_str()
            };
            nested_results.extend(walk(child, nested_folder, seen));
        }

        let mut records = Vec::new();
        for child in children(dictionary) {
            records.extend(walk(child, folder, seen));
        }
        records.extend(nested_results);
        return records;
    }

    if let Some(array) = value.as_array() {
        return array
            .iter()
            .flat_map(|child| walk(child, inherited_folder, seen))
            .collect();
    }

    Vec::new()
}

fn children(dictionary: &plist::Dictionary) -> Vec<&Value> {
    let mut result = Vec::new();
    for (key, value) in dictionary {
        if !contains_ascii_case_insensitive(CHILD_KEYS, key) {
            continue;
        }
        if let Some(array) = value.as_array() {
            result.extend(array.iter());
        }
        if value.as_dictionary().is_some() {
            result.push(value);
        }
    }
    result
}

fn connection(dictionary: &plist::Dictionary, inherited_folder: &str) -> Option<Record> {
    let host = first(dictionary, &["host", "hostname", "server", "address"]);
    if host.is_empty() {
        return None;
    }

    let port_value = first(dictionary, &["port", "portNumber", "portnumber"]);
    let port = port_value
        .parse::<i64>()
        .ok()
        .filter(|port| (1..=i64::from(u16::MAX)).contains(port))
        .unwrap_or(3306) as u16;
    let explicit_name = first(
        dictionary,
        &[
            "favoriteName",
            "connectionName",
            "displayName",
            "name",
            "title",
        ],
    );
    let name = if explicit_name.is_empty() {
        format!("{host}:{port}")
    } else {
        explicit_name
    };
    let explicit_folder = first(dictionary, &["folder", "folderName", "group", "groupName"]);
    let folder = if explicit_folder.is_empty() {
        inherited_folder.to_owned()
    } else {
        explicit_folder
    };
    let ssl = first(dictionary, &["sslMode", "tlsMode", "useSSL", "ssl"]).to_lowercase();
    let tls_mode = if ["0", "false", "no", "disabled", "none"].contains(&ssl.as_str()) {
        ProfileTlsMode::Disabled
    } else if ["required", "verifyca", "verifyidentity"].contains(&ssl.as_str()) {
        ProfileTlsMode::Required
    } else {
        ProfileTlsMode::Preferred
    };

    Some(Record {
        name: truncate_graphemes(&name, 256),
        host: truncate_graphemes(&host, 255),
        port,
        username: truncate_graphemes(&first(dictionary, &["username", "user", "login"]), 256),
        password: first(dictionary, &["password", "pass"]),
        database: nonempty_truncated(
            &first(dictionary, &["defaultDatabase", "database", "db", "schema"]),
            64,
        ),
        folder: nonempty_truncated(&folder, 128),
        tls_mode,
    })
}

fn first(dictionary: &plist::Dictionary, aliases: &[&str]) -> String {
    for alias in aliases {
        if let Some((_, value)) = dictionary
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(alias))
        {
            if let Some(string) = value.as_string() {
                let trimmed = string.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            } else if let Some(boolean) = value.as_boolean() {
                return if boolean { "1" } else { "0" }.to_owned();
            } else if let Some(integer) = value.as_signed_integer() {
                return integer.to_string();
            } else if let Some(integer) = value.as_unsigned_integer() {
                return integer.to_string();
            } else if let Some(real) = value.as_real() {
                return real.to_string();
            }
        }
    }
    String::new()
}

fn normalize_folder(value: &str) -> String {
    value.to_lowercase().replace(' ', "")
}

fn is_generic_folder(normalized: &str) -> bool {
    GENERIC_FOLDERS.contains(&normalized)
}

fn contains_ascii_case_insensitive(values: &[&str], value: &str) -> bool {
    values
        .iter()
        .any(|candidate| value.eq_ignore_ascii_case(candidate))
}

fn truncate_graphemes(value: &str, limit: usize) -> String {
    UnicodeSegmentation::graphemes(value, true)
        .take(limit)
        .collect()
}

fn nonempty_truncated(value: &str, limit: usize) -> Option<String> {
    let value = truncate_graphemes(value, limit);
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn stable_id(record: &Record) -> String {
    let stable = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        record.folder.as_deref().unwrap_or(""),
        record.name,
        record.host.to_lowercase(),
        record.port,
        record.username
    );
    let digest = Sha256::digest(stable.as_bytes());
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    // Match the source's exact string slicing: it replaces the character at
    // hex index 12 with "5" and retains the original index 13 onward.
    format!(
        "{}-{}-5{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[16..20],
        &hex[20..32]
    )
    .to_ascii_uppercase()
}

#[cfg(test)]
mod tests {
    use super::{parse, parse_url, parse_url_form, ImportError, UrlImportError};
    use my_dbms_ffi::{ProfileAccessMode, ProfileEngine, ProfileTlsMode};
    use plist::{Dictionary, Value};
    use unicode_segmentation::UnicodeSegmentation;

    fn dict(entries: impl IntoIterator<Item = (impl Into<String>, Value)>) -> Value {
        Value::Dictionary(
            entries
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        )
    }

    fn string(value: &str) -> Value {
        Value::String(value.to_owned())
    }

    fn basic_connection() -> Value {
        dict([
            ("hostname", string(" db.example ")),
            ("connectionName", string(" Prod ")),
            ("portNumber", Value::Integer(3307.into())),
            ("user", string(" alice ")),
            ("pass", string("secret")),
            ("database", string(" app ")),
            ("useSSL", Value::Boolean(false)),
        ])
    }

    #[test]
    fn imported_favorites_round_trip_through_the_real_profile_store_idempotently() {
        struct TemporaryStore(std::path::PathBuf);
        impl Drop for TemporaryStore {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "mydbms-import-contract-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let temporary = TemporaryStore(directory);
        let engine = my_dbms_ffi::ExplorerEngine::open(
            temporary
                .0
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .unwrap();
        let bytes = plist_bytes(&basic_connection(), true);
        let mut expected_id = String::new();
        for _ in 0..2 {
            for input in parse(&bytes).unwrap() {
                expected_id = input.id.clone();
                engine.save_profile(input).unwrap();
            }
        }
        let profiles = engine.list_profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, expected_id);
        assert_eq!(profiles[0].name, "Prod");
        assert_eq!(profiles[0].access_mode, ProfileAccessMode::ReadOnly);
        assert_eq!(profiles[0].default_database.as_deref(), Some("app"));
        drop(engine);
    }

    fn plist_bytes(value: &Value, binary: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        if binary {
            value
                .to_writer_binary(&mut bytes)
                .expect("binary plist writes");
        } else {
            value.to_writer_xml(&mut bytes).expect("XML plist writes");
        }
        bytes
    }

    fn assert_base_mapping(profile: &my_dbms_ffi::ConnectionProfileInput) {
        assert_eq!(profile.name, "Prod");
        assert_eq!(profile.host, "db.example");
        assert_eq!(profile.port, 3307);
        assert_eq!(profile.username, "alice");
        assert_eq!(profile.password, "secret");
        assert_eq!(profile.default_database.as_deref(), Some("app"));
        assert_eq!(profile.access_mode, ProfileAccessMode::ReadOnly);
        assert_eq!(profile.tls_mode, ProfileTlsMode::Disabled);
        assert_eq!(profile.engine, ProfileEngine::MySql);
        assert!(profile.replace_saved_password);
        assert!(profile.d1_account_id.is_none());
    }

    #[test]
    fn parses_xml_and_binary_plists() {
        let root = dict([("favorites", Value::Array(vec![basic_connection()]))]);

        for binary in [false, true] {
            let parsed = parse(&plist_bytes(&root, binary)).expect("valid plist parses");
            assert_eq!(parsed.len(), 1);
            assert_base_mapping(&parsed[0]);
            assert!(!format!("{:?}", parsed[0]).contains("secret"));
        }
    }

    #[test]
    fn walks_folders_and_applies_favorite_aliases() {
        let root = dict([(
            "FavoriteFolders",
            Value::Array(vec![dict([
                ("folderName", string(" Production ")),
                ("children", Value::Array(vec![basic_connection()])),
            ])]),
        )]);

        let parsed = parse(&plist_bytes(&root, false)).expect("folder favorite parses");
        assert_eq!(parsed.len(), 1);
        assert_base_mapping(&parsed[0]);
        assert_eq!(parsed[0].folder.as_deref(), Some("Production"));
    }

    #[test]
    fn deduplicates_case_insensitive_host_and_name_with_port() {
        let first = dict([
            ("host", string("DB.EXAMPLE")),
            ("name", string("Primary")),
            ("port", Value::Integer(3306.into())),
        ]);
        let duplicate = dict([
            ("server", string("db.example")),
            ("favoriteName", string("primary")),
            ("port", Value::Integer(3306.into())),
        ]);
        let other_port = dict([
            ("host", string("db.example")),
            ("name", string("primary")),
            ("port", Value::Integer(3307.into())),
        ]);
        let root = Value::Array(vec![first, duplicate, other_port]);

        let parsed = parse(&plist_bytes(&root, true)).expect("favorites parse");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "Primary");
        assert_eq!(parsed[1].port, 3307);
    }

    #[test]
    fn accepts_boolean_and_numeric_values_and_uses_safe_port_default() {
        let root = dict([(
            "connections",
            Value::Array(vec![dict([
                ("address", string("db.example")),
                ("displayName", Value::Integer(42.into())),
                ("port", Value::Integer(70_000.into())),
                ("ssl", Value::Boolean(true)),
            ])]),
        )]);

        let parsed = parse(&plist_bytes(&root, false)).expect("number fields parse");
        assert_eq!(parsed[0].name, "42");
        assert_eq!(parsed[0].port, 3306);
        assert_eq!(parsed[0].tls_mode, ProfileTlsMode::Preferred);
    }

    #[test]
    fn computes_swift_stable_id_exactly() {
        let root = dict([(
            "folders",
            Value::Array(vec![dict([
                ("name", string("Shared")),
                (
                    "items",
                    Value::Array(vec![dict([
                        ("host", string("DB.EXAMPLE")),
                        ("favoriteName", string("Prod")),
                        ("port", Value::Integer(3307.into())),
                        ("username", string("alice")),
                    ])]),
                ),
            ])]),
        )]);

        let parsed = parse(&plist_bytes(&root, true)).expect("favorite parses");
        assert_eq!(parsed[0].id, "45F922C1-05FC-543B-38FF-CFA8C2BCC14A");
    }

    #[test]
    fn truncates_by_swift_grapheme_count() {
        let combining = format!("{}e\u{301}z", "a".repeat(254));
        let root = dict([(
            "items",
            Value::Array(vec![dict([
                ("host", string(&combining)),
                ("name", string("ok")),
            ])]),
        )]);

        let parsed = parse(&plist_bytes(&root, false)).expect("favorite parses");
        assert_eq!(parsed[0].host.graphemes(true).count(), 255);
        assert!(parsed[0].host.ends_with('\u{301}'));
        assert!(!parsed[0].host.ends_with('z'));
    }

    #[test]
    fn returns_fixed_errors_for_invalid_and_connection_free_plists() {
        assert!(matches!(
            parse(b"not a property list"),
            Err(ImportError::Unreadable)
        ));

        let no_connections = dict([("title", string("Nothing here"))]);
        assert!(matches!(
            parse(&plist_bytes(&no_connections, false)),
            Err(ImportError::NoConnections)
        ));
        assert_eq!(
            ImportError::Unreadable.to_string(),
            "The Sequel Ace favorites file could not be read."
        );
    }

    #[test]
    fn import_error_variants_produce_distinct_messages() {
        let unreadable = ImportError::Unreadable.to_string();
        let no_connections = ImportError::NoConnections.to_string();
        assert_ne!(unreadable, no_connections);
        assert_eq!(
            unreadable,
            "The Sequel Ace favorites file could not be read."
        );
        assert_eq!(
            no_connections,
            "No connection favorites were recognized in that file."
        );
    }

    #[test]
    fn nested_dictionary_walk_uses_key_as_folder() {
        let mut nested = Dictionary::new();
        nested.insert("host".to_owned(), string("db.example"));
        nested.insert("name".to_owned(), string("Nested"));
        let root = dict([("Work", Value::Dictionary(nested))]);

        let parsed = parse(&plist_bytes(&root, false)).expect("nested favorite parses");
        assert_eq!(parsed[0].folder.as_deref(), Some("Work"));
    }

    fn assert_full_url_mapping(input: &my_dbms_ffi::ConnectionProfileInput) {
        assert_eq!(input.name, "app");
        assert_eq!(input.host, "db.example");
        assert_eq!(input.port, 3307);
        assert_eq!(input.username, "alice");
        assert_eq!(input.password, "s3cr3t");
        assert_eq!(input.default_database.as_deref(), Some("app"));
        assert_eq!(input.access_mode, ProfileAccessMode::ReadOnly);
        assert_eq!(input.tls_mode, ProfileTlsMode::Preferred);
        assert_eq!(input.engine, ProfileEngine::MySql);
        assert!(input.replace_saved_password);
        assert!(input.d1_account_id.is_none());
        assert!(!format!("{:?}", input).contains("s3cr3t"));
    }

    #[test]
    fn parses_full_mysql_url_with_plist_import_mapping() {
        let input = parse_url("mysql://alice:s3cr3t@db.example:3307/app").expect("url parses");
        assert_full_url_mapping(&input);
        let equivalent = dict([
            ("host", string("db.example")),
            ("connectionName", string("app")),
            ("port", Value::Integer(3307.into())),
            ("user", string("alice")),
            ("pass", string("s3cr3t")),
            ("database", string("app")),
        ]);
        let from_plist = &parse(&plist_bytes(&equivalent, false)).unwrap()[0];
        assert_eq!(input.id, from_plist.id, "both paths share one mapping");
    }

    #[test]
    fn parses_url_without_password_or_port() {
        let input = parse_url("mysql://alice@db.example/app").expect("url parses");
        assert_eq!(input.username, "alice");
        assert_eq!(input.password, "");
        assert_eq!(input.port, 3306);
        assert_eq!(input.default_database.as_deref(), Some("app"));
    }

    #[test]
    fn parses_url_without_userinfo_and_derives_name_without_database() {
        let input = parse_url("mysql://db.example:3307").expect("url parses");
        assert_eq!(input.username, "");
        assert_eq!(input.password, "");
        assert_eq!(input.name, "db.example:3307");
        assert!(input.default_database.is_none());
    }

    #[test]
    fn percent_decodes_credentials_and_database() {
        let input = parse_url("mysql://a%40x:p%3A%40ss@db.example/app%2Dprod").expect("url parses");
        assert_eq!(input.username, "a@x");
        assert_eq!(input.password, "p:@ss");
        assert_eq!(input.default_database.as_deref(), Some("app-prod"));
    }

    #[test]
    fn supports_bracketed_ipv6_host() {
        let input = parse_url("mysql://alice:pw@[::1]:3307/app").expect("url parses");
        assert_eq!(input.host, "::1");
        assert_eq!(input.port, 3307);
    }

    #[test]
    fn rejects_unsupported_schemes_without_echoing_them() {
        for url in ["sqlite://file.db", "https://db.example/app"] {
            let error = parse_url(url).expect_err("unsupported scheme is rejected");
            assert_eq!(error, UrlImportError::UnsupportedScheme);
            assert!(!error.to_string().contains("sqlite"));
            assert!(!error.to_string().contains("https"));
        }
    }

    #[test]
    fn rejects_malformed_urls_with_fixed_errors() {
        for url in [
            "",
            "mysql://",
            "mysql:///app",
            "mysql://alice@host:70000/app",
            "mysql://alice@host:abc/app",
            "mysql://alice@host:0/app",
            "mysql://@host/app",
            "mysql://alice@host/app?ssl=1",
            "mysql://alice@host/app#fragment",
            "mysql://alice@host/app/extra",
            "mysql://alice:%ZZ@host/app",
            "mysql://::1/app",
            "mysql://alice@[::1]x/app",
        ] {
            assert_eq!(
                parse_url(url).expect_err(url),
                UrlImportError::Malformed,
                "url: {url}"
            );
        }
    }

    #[test]
    fn url_validation_matches_the_profile_form_and_redacts_credentials() {
        let error = parse_url("mysql://alice:s3cr3t@%20:3306/app").expect_err("blank host");
        let mut form = parse_url_form("mysql://alice:s3cr3t@db.example:3306/app").unwrap();
        form.host.clear();
        assert_eq!(error.to_string(), form.validation_message().unwrap());
        assert!(!error.to_string().contains("s3cr3t"));
        assert!(!format!("{error:?}").contains("s3cr3t"));
        assert_eq!(form.validate().unwrap_err(), error.to_string());
    }

    #[test]
    fn url_prefill_form_is_valid_and_ready_for_the_editor() {
        let form = parse_url_form("mysql://alice:s3cr3t@db.example:3307/app").unwrap();
        assert_eq!(form.validate(), Ok(()));
        assert_eq!(form.name, "app");
        assert_eq!(form.host, "db.example");
        assert_eq!(form.port, "3307");
        assert_eq!(form.username, "alice");
        assert_eq!(form.password, "s3cr3t");
        assert_eq!(form.default_database, "app");
        assert_eq!(form.engine, crate::profile_form::ProfileEngine::MySql);
        assert_eq!(
            form.access_mode,
            crate::profile_form::ProfileAccessMode::ReadOnly
        );
        assert!(!format!("{form:?}").contains("s3cr3t"));
    }

    #[test]
    fn url_errors_never_echo_the_password() {
        for url in [
            "mysql://alice:s3cr3t@db.example:70000/app",
            "mysql://alice:s3cr3t@%20:3306/app",
            "sqlite://alice:s3cr3t@db.example/app",
        ] {
            let error = parse_url(url).expect_err(url);
            assert!(!error.to_string().contains("s3cr3t"), "url: {url}");
            assert!(!format!("{error:?}").contains("s3cr3t"), "url: {url}");
        }
    }
}
