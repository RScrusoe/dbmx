//! Pure command-palette query, item, and ranking model.
//!
//! The host supplies catalog/history/tab snapshots as inputs. This module does
//! no I/O and owns no catalog cache; in particular, database catalogs remain
//! bounded host inputs and table catalogs are not prewarmed here.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

pub const MAXIMUM_RESULTS: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub access_mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Database {
    pub profile_id: String,
    pub name: String,
}

impl Database {
    pub fn identity(&self) -> String {
        format!("{}:{}", self.profile_id, self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Table {
    pub database: Database,
    pub name: String,
}

impl Table {
    pub fn identity(&self) -> String {
        format!("{}:{}", self.database.identity(), self.name)
    }
}

/// Section a palette row belongs to. The actions list renders a header when
/// the section changes, in this fixed order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Navigate,
    Table,
    Query,
    Connection,
    Diagnostics,
    App,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Self::Navigate => "Navigate",
            Self::Table => "Table",
            Self::Query => "Query",
            Self::Connection => "Connection",
            Self::Diagnostics => "Diagnostics",
            Self::App => "App",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Navigate => "navigate",
            Self::Table => "table",
            Self::Query => "query",
            Self::Connection => "connection",
            Self::Diagnostics => "diagnostics",
            Self::App => "app",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    BrowseTable,
    RecentTables,
    OpenDatabaseChooser,
    NewTab,
    DuplicateTab,
    Back,
    Forward,
    ChangeTable,
    PreviousTable,
    NextTable,
    RefreshPage,
    ReloadTables,
    AddFilter,
    ClearFilters,
    ExportTable,
    ToggleInspector,
    ProfileColumnData,
    RefreshObjectCatalog,
    ChangeDatabase,
    Reconnect,
    RefreshDatabaseCatalog,
    CompareDatabases,
    OpenDiagnostics,
    ScanSchema,
    OpenSettings,
    OpenCheatSheet,
}

impl Action {
    pub const ALL: [Self; 26] = [
        Self::BrowseTable,
        Self::RecentTables,
        Self::OpenDatabaseChooser,
        Self::NewTab,
        Self::DuplicateTab,
        Self::Back,
        Self::Forward,
        Self::ChangeTable,
        Self::PreviousTable,
        Self::NextTable,
        Self::RefreshPage,
        Self::ReloadTables,
        Self::AddFilter,
        Self::ClearFilters,
        Self::ExportTable,
        Self::ToggleInspector,
        Self::ProfileColumnData,
        Self::RefreshObjectCatalog,
        Self::ChangeDatabase,
        Self::Reconnect,
        Self::RefreshDatabaseCatalog,
        Self::CompareDatabases,
        Self::OpenDiagnostics,
        Self::ScanSchema,
        Self::OpenSettings,
        Self::OpenCheatSheet,
    ];

    pub fn group(self) -> Group {
        match self {
            Self::BrowseTable
            | Self::RecentTables
            | Self::OpenDatabaseChooser
            | Self::NewTab
            | Self::DuplicateTab
            | Self::Back
            | Self::Forward => Group::Navigate,
            Self::ChangeTable
            | Self::PreviousTable
            | Self::NextTable
            | Self::RefreshPage
            | Self::ReloadTables
            | Self::AddFilter
            | Self::ClearFilters
            | Self::ExportTable
            | Self::ToggleInspector => Group::Table,
            Self::ProfileColumnData | Self::RefreshObjectCatalog => Group::Query,
            Self::ChangeDatabase
            | Self::Reconnect
            | Self::RefreshDatabaseCatalog
            | Self::CompareDatabases => Group::Connection,
            Self::OpenDiagnostics | Self::ScanSchema => Group::Diagnostics,
            Self::OpenSettings | Self::OpenCheatSheet => Group::App,
        }
    }

    /// The matching `keybind_catalog.rs` action name, when this palette action
    /// is backed by a catalogued chord.
    pub fn catalog_action(self) -> Option<&'static str> {
        match self {
            Self::NewTab => Some("New tab"),
            Self::DuplicateTab => Some("Duplicate tab"),
            Self::OpenDatabaseChooser => Some("Open database chooser"),
            Self::AddFilter => Some("Add filter"),
            Self::ClearFilters => Some("Clear all filters"),
            Self::ChangeTable => Some("Quick table jump"),
            Self::PreviousTable => Some("Previous table"),
            Self::NextTable => Some("Next table"),
            Self::ToggleInspector => Some("Toggle row inspector"),
            Self::Back | Self::Forward => Some("Back / forward through table history"),
            Self::OpenDiagnostics => Some("Toggle diagnostics"),
            Self::OpenCheatSheet => Some("Show keyboard shortcuts"),
            _ => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::BrowseTable => "Quick jump…",
            Self::RecentTables => "Recent tables…",
            Self::OpenDatabaseChooser => "Open database chooser",
            Self::NewTab => "New tab",
            Self::DuplicateTab => "Duplicate tab",
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::ChangeTable => "Change table…",
            Self::PreviousTable => "Previous table",
            Self::NextTable => "Next table",
            Self::RefreshPage => "Refresh page",
            Self::ReloadTables => "Reload tables",
            Self::AddFilter => "Add filter",
            Self::ClearFilters => "Clear filters",
            Self::ExportTable => "Export full table…",
            Self::ToggleInspector => "Toggle inspector",
            Self::ProfileColumnData => "Profile column data…",
            Self::RefreshObjectCatalog => "Refresh object catalog",
            Self::ChangeDatabase => "Change database…",
            Self::Reconnect => "Reconnect",
            Self::RefreshDatabaseCatalog => "Refresh database catalog",
            Self::CompareDatabases => "Compare databases",
            Self::OpenDiagnostics => "Open diagnostics",
            Self::ScanSchema => "Scan schema",
            Self::OpenSettings => "Open settings",
            Self::OpenCheatSheet => "Keyboard shortcuts",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::BrowseTable => "Open a connection, database, and table in a new tab",
            Self::RecentTables => "Reopen a recently visited table in a new tab",
            Self::OpenDatabaseChooser => "Choose a database on the current connection",
            Self::NewTab => "Open an empty tab",
            Self::DuplicateTab => "Open this connection and database in a new tab",
            Self::Back => "Return to the previous table in this tab",
            Self::Forward => "Return to the next table in this tab",
            Self::ChangeTable => "Choose another table in the current database",
            Self::PreviousTable => "Switch to the previous table in the sidebar list",
            Self::NextTable => "Switch to the next table in the sidebar list",
            Self::RefreshPage => "Refetch the current page with diff highlighting",
            Self::ReloadTables => "Refetch this database's table catalog",
            Self::AddFilter => "Open the filter editor for this table",
            Self::ClearFilters => "Remove all filter rows from this table",
            Self::ExportTable => "Save every row of this table to a file",
            Self::ToggleInspector => "Show or hide details for the selected row",
            Self::ProfileColumnData => {
                "Profile a column of the current table over a bounded MySQL sample"
            }
            Self::RefreshObjectCatalog => "Refetch this database's object-name catalog",
            Self::ChangeDatabase => "Switch this tab to another database on the current connection",
            Self::Reconnect => "Reconnect the current connection profile",
            Self::RefreshDatabaseCatalog => "Refetch the profile's database catalog",
            Self::CompareDatabases => "Compare this database's structure and rows with another",
            Self::OpenDiagnostics => "Inspect SQL, latency, cache, and connection activity",
            Self::ScanSchema => "Scan the current table's schema for problems",
            Self::OpenSettings => "Show application settings",
            Self::OpenCheatSheet => "Show every keyboard shortcut",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::BrowseTable => "browseTable",
            Self::RecentTables => "recentTables",
            Self::OpenDatabaseChooser => "openDatabaseChooser",
            Self::NewTab => "newTab",
            Self::DuplicateTab => "duplicateTab",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::ChangeTable => "changeTable",
            Self::PreviousTable => "previousTable",
            Self::NextTable => "nextTable",
            Self::RefreshPage => "refreshPage",
            Self::ReloadTables => "reloadTables",
            Self::AddFilter => "addFilter",
            Self::ClearFilters => "clearFilters",
            Self::ExportTable => "exportTable",
            Self::ToggleInspector => "toggleInspector",
            Self::ProfileColumnData => "profileColumnData",
            Self::RefreshObjectCatalog => "refreshObjectCatalog",
            Self::ChangeDatabase => "changeDatabase",
            Self::Reconnect => "reconnect",
            Self::RefreshDatabaseCatalog => "refreshDatabaseCatalog",
            Self::CompareDatabases => "compareDatabases",
            Self::OpenDiagnostics => "openDiagnostics",
            Self::ScanSchema => "scanSchema",
            Self::OpenSettings => "openSettings",
            Self::OpenCheatSheet => "cheatSheet",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    Table(Table),
    Database(Database),
    Connection(Profile),
    // why: the palette model does not currently emit these destinations, but
    // navigation_host.rs handlers and command_palette_view.rs branches still
    // consume them; keep them until the Swift-parity decision is made.
    #[allow(dead_code)]
    LoadDatabaseCatalog {
        profile_id: String,
    },
    #[allow(dead_code)]
    LoadTableCatalog(Database),
    #[allow(dead_code)]
    Tab {
        context_id: String,
        title: String,
    },
    RecentDestination {
        table: Table,
        context_id: String,
    },
    /// A user-authored saved SQL snippet (F-092). Its SQL is never dispatched
    /// directly from here: the host feeds it through the console's validated
    /// single-statement and policy path.
    SavedSnippet {
        id: String,
        name: String,
        sql: String,
    },
    Action(Action),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Host-facing stable row identity (for example `table:<table identity>`).
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub destination: Destination,
    /// 0 is most recent; `None` means never used.
    pub recency_rank: Option<i64>,
    pub frequency: Option<i64>,
    /// When present, matching uses this complete string instead of title.
    pub search_text: Option<String>,
}

impl Item {
    pub fn action(action: Action) -> Self {
        Self {
            id: format!("action:{}", action.id()),
            title: action.title().into(),
            subtitle: Some(action.subtitle().into()),
            destination: Destination::Action(action),
            recency_rank: None,
            frequency: None,
            search_text: None,
        }
    }
    pub fn database(database: Database, id_prefix: &str) -> Self {
        Self {
            id: format!("{id_prefix}{}", database.identity()),
            title: database.name.clone(),
            subtitle: Some("Database".into()),
            destination: Destination::Database(database),
            recency_rank: None,
            frequency: None,
            search_text: None,
        }
    }
    pub fn table(table: Table, id_prefix: &str, subtitle: Option<String>) -> Self {
        Self {
            id: format!("{id_prefix}{}", table.identity()),
            title: table.name.clone(),
            subtitle,
            destination: Destination::Table(table),
            recency_rank: None,
            frequency: None,
            search_text: None,
        }
    }
}

/// F5: where an object-name result should go. Tables use the existing palette
/// table destination; source-bearing objects need the F4 read-only viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectTarget {
    Table {
        database: Database,
        name: String,
    },
    Source {
        kind: String,
        schema: String,
        name: String,
        owner_table: Option<String>,
        qualified_name: String,
    },
}

/// One searchable object result plus its destination intent. `Item.search_text`
/// carries the kind and owner so the existing palette filter finds objects by
/// name without any new palette chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectPaletteItem {
    pub item: Item,
    pub target: ObjectTarget,
}

/// Builds bounded, in-memory-searchable palette rows from one object catalog.
/// Does not fetch, cache or persist anything.
#[must_use]
pub fn object_catalog_items(
    profile_id: &str,
    database_name: &str,
    objects: &[my_dbms_ffi::object_search::ObjectRecord],
) -> Vec<ObjectPaletteItem> {
    objects
        .iter()
        .map(|object| {
            let search_text = match object.kind.as_str() {
                "TRIGGER" => format!(
                    "{} {} {} {}",
                    object.kind,
                    object.name,
                    object.owner_table.as_deref().unwrap_or(""),
                    object.qualified_name
                ),
                _ => format!("{} {} {}", object.kind, object.name, object.qualified_name),
            };
            let target = if object.kind == "TABLE" {
                ObjectTarget::Table {
                    database: Database {
                        profile_id: profile_id.to_owned(),
                        name: database_name.to_owned(),
                    },
                    name: object.name.clone(),
                }
            } else {
                ObjectTarget::Source {
                    kind: object.kind.clone(),
                    schema: object.schema.clone(),
                    name: object.name.clone(),
                    owner_table: object.owner_table.clone(),
                    qualified_name: object.qualified_name.clone(),
                }
            };
            let item = Item {
                id: format!("obj:{}:{}", object.kind, object.qualified_name),
                title: object.name.clone(),
                subtitle: Some(format!(
                    "{}{}",
                    object.kind,
                    object
                        .owner_table
                        .as_ref()
                        .map(|owner| format!(" · {owner}"))
                        .unwrap_or_default()
                )),
                destination: Destination::Table(Table {
                    database: Database {
                        profile_id: profile_id.to_owned(),
                        name: database_name.to_owned(),
                    },
                    name: object.name.clone(),
                }),
                recency_rank: None,
                frequency: None,
                search_text: Some(search_text),
            };
            ObjectPaletteItem { item, target }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layer {
    Default,
    Connections,
    BrowseDatabases {
        profile_id: String,
    },
    BrowseTables {
        database: Database,
    },
    RecentTables,
    Databases,
    Tables {
        database: Database,
    },
    Actions,
    /// F5: current-database object-name catalog, entered with `obj:`.
    Objects,
}

impl Layer {
    pub fn label(&self) -> String {
        match self {
            Self::Default => "Search".into(),
            Self::Connections => "Browse · Connection".into(),
            Self::BrowseDatabases { .. } => "Browse · Database".into(),
            Self::BrowseTables { .. } => "Browse · Table".into(),
            Self::RecentTables => "Recent tables".into(),
            Self::Databases => "Databases".into(),
            Self::Tables { .. } => "Tables".into(),
            Self::Actions => "Actions".into(),
            Self::Objects => "Objects".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub layer: Layer,
    pub text: String,
}

impl Query {
    pub fn parse(raw: &str, current: &Layer) -> Self {
        match current {
            Layer::Connections
            | Layer::BrowseDatabases { .. }
            | Layer::BrowseTables { .. }
            | Layer::Tables { .. }
            | Layer::RecentTables
            | Layer::Actions
            | Layer::Objects => Self {
                layer: current.clone(),
                text: raw.into(),
            },
            Layer::Default | Layer::Databases => {
                if let Some(rest) = raw.strip_prefix('>') {
                    return Self {
                        layer: Layer::Actions,
                        text: rest.into(),
                    };
                }
                let lower = raw.to_lowercase();
                let prefix = if lower.starts_with("connection:") {
                    Some("connection:")
                } else if lower.starts_with("conn:") {
                    Some("conn:")
                } else {
                    None
                };
                if let Some(prefix) = prefix {
                    return Self {
                        layer: Layer::Connections,
                        text: raw[prefix.len()..].into(),
                    };
                }
                if lower.starts_with("obj:") {
                    let rest = &raw[4..];
                    if matches!(current, Layer::Objects) || !rest.is_empty() {
                        return Self {
                            layer: Layer::Objects,
                            text: rest.into(),
                        };
                    }
                    return Self {
                        layer: Layer::Default,
                        text: String::new(),
                    };
                }
                if lower.starts_with("db:") {
                    let rest = &raw[3..];
                    if matches!(current, Layer::Databases) || !rest.is_empty() {
                        return Self {
                            layer: Layer::Databases,
                            text: rest.into(),
                        };
                    }
                    return Self {
                        layer: Layer::Default,
                        text: String::new(),
                    };
                }
                Self {
                    layer: Layer::Default,
                    text: raw.into(),
                }
            }
        }
    }

    pub fn exit(layer: &Layer) -> Option<Layer> {
        match layer {
            Layer::Default => None,
            Layer::Connections
            | Layer::Databases
            | Layer::Actions
            | Layer::Objects
            | Layer::Tables { .. }
            | Layer::RecentTables => Some(Layer::Default),
            Layer::BrowseDatabases { .. } => Some(Layer::Connections),
            Layer::BrowseTables { database } => Some(Layer::BrowseDatabases {
                profile_id: database.profile_id.clone(),
            }),
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub score: i64,
    pub matched_indexes: Vec<usize>,
}

#[cfg(test)]
pub fn fuzzy_match(query: &str, target: &str) -> Option<Match> {
    fuzzy_match_graphemes(
        &graphemes(&query.to_lowercase()),
        &graphemes(&target.to_lowercase()),
    )
}

fn graphemes(s: &str) -> Vec<String> {
    UnicodeSegmentation::graphemes(s, true)
        .map(str::to_owned)
        .collect()
}

/// Shared matcher. `indexes` records matched positions for highlighting when
/// the caller needs them; ranking passes `None` so a keystroke over thousands
/// of candidates allocates nothing per match.
fn match_graphemes(
    query: &[String],
    target: &[String],
    mut indexes: Option<&mut Vec<usize>>,
) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let mut score = 0i64;
    let mut matched = 0usize;
    let mut previous: Option<usize> = None;
    for q in query {
        let start = previous.map_or(0, |i| i + 1);
        let index = target.get(start..)?.iter().position(|c| c == q)? + start;
        if previous.is_some_and(|p| index == p + 1) {
            score += 12;
        } else if index == 0 {
            score += 25;
        } else if previous.is_some() {
            score -= 3;
        } else {
            score -= index.min(8) as i64;
        }
        if let Some(indexes) = indexes.as_deref_mut() {
            indexes.push(index);
        }
        matched += 1;
        previous = Some(index);
    }
    score -= target.len().saturating_sub(matched) as i64;
    Some(score)
}

#[cfg(test)]
fn fuzzy_match_graphemes(query: &[String], target: &[String]) -> Option<Match> {
    let mut indexes = Vec::with_capacity(query.len());
    let score = match_graphemes(query, target, Some(&mut indexes))?;
    Some(Match {
        score,
        matched_indexes: indexes,
    })
}

fn fuzzy_score_graphemes(query: &[String], target: &[String]) -> Option<i64> {
    match_graphemes(query, target, None)
}

/// Convert grapheme indexes from `fuzzy_match` into UTF-8 byte ranges for UI text APIs.
#[cfg(test)]
pub fn matched_byte_ranges(target: &str, indexes: &[usize]) -> Vec<std::ops::Range<usize>> {
    let boundaries: Vec<usize> = target
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain(std::iter::once(target.len()))
        .collect();
    let mut sorted = indexes.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for idx in sorted {
        if idx + 1 >= boundaries.len() {
            continue;
        }
        let range = boundaries[idx]..boundaries[idx + 1];
        if let Some(last) = ranges.last_mut() {
            if last.end == range.start {
                last.end = range.end;
                continue;
            }
        }
        ranges.push(range);
    }
    ranges
}

/// A palette row with its search target already lowercased and split into
/// graphemes. Building these once per candidate list keeps every keystroke
/// free of per-item string and grapheme allocations.
#[derive(Clone, Debug)]
pub struct PreparedItem {
    pub item: Item,
    search: Rc<[String]>,
    /// Lowercased title graphemes for the natural-order tie-break, so sorting
    /// never re-splits a title inside a comparison.
    title: Rc<[String]>,
}

impl PreparedItem {
    pub fn new(item: Item) -> Self {
        let search = {
            let target = item.search_text.as_deref().unwrap_or(&item.title);
            graphemes(&target.to_lowercase()).into()
        };
        let title = graphemes(&item.title.to_lowercase()).into();
        Self {
            item,
            search,
            title,
        }
    }

    fn search(&self) -> &[String] {
        &self.search
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedResults {
    pub items: Vec<Item>,
    pub is_truncated: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Model;

impl Model {
    /// Convenience entry for callers that hold plain rows. It prepares them on
    /// the spot; interactive ranking reuses [`PreparedItem`]s instead.
    #[cfg(test)]
    pub fn rank(&self, items: &[Item], query: &str) -> RankedResults {
        let prepared = items
            .iter()
            .cloned()
            .map(PreparedItem::new)
            .collect::<Vec<_>>();
        self.rank_prepared(&prepared, query)
    }

    pub fn rank_prepared(&self, items: &[PreparedItem], query: &str) -> RankedResults {
        if query.trim().is_empty() {
            return self.rank_recency(items);
        }
        let query_chars = graphemes(&query.to_lowercase());
        let mut scored: Vec<(usize, i64)> = items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                fuzzy_score_graphemes(&query_chars, item.search()).map(|score| (i, score))
            })
            .collect();
        scored.sort_by(|(li, ls), (ri, rs)| {
            rs.cmp(ls)
                .then_with(|| {
                    items[*li]
                        .item
                        .recency_rank
                        .unwrap_or(i64::MAX)
                        .cmp(&items[*ri].item.recency_rank.unwrap_or(i64::MAX))
                })
                .then_with(|| {
                    items[*ri]
                        .item
                        .frequency
                        .unwrap_or(0)
                        .cmp(&items[*li].item.frequency.unwrap_or(0))
                })
                .then_with(|| {
                    localized_standard_cmp_graphemes(&items[*li].title, &items[*ri].title)
                })
        });
        let truncated = scored.len() > MAXIMUM_RESULTS;
        let ranked = scored
            .into_iter()
            .take(MAXIMUM_RESULTS)
            .map(|(i, _)| items[i].item.clone())
            .collect();
        RankedResults {
            items: ranked,
            is_truncated: truncated,
        }
    }

    /// Ranks as usual, then promotes pinned destinations to the front while
    /// preserving their relative order and the order of everything else.
    /// Pinned identities are the stable item ids produced by [`Item::table`]
    /// (and the matching recent-destination ids). An empty set makes this
    /// behave exactly like [`Self::rank_prepared`].
    pub fn rank_promoting_pins(
        &self,
        items: &[PreparedItem],
        query: &str,
        pinned_ids: &HashSet<String>,
    ) -> RankedResults {
        let mut ranked = self.rank_prepared(items, query);
        if pinned_ids.is_empty() || ranked.items.is_empty() {
            return ranked;
        }
        let mut pinned = Vec::new();
        let mut rest = Vec::with_capacity(ranked.items.len());
        for item in ranked.items.drain(..) {
            if pinned_ids.contains(&item.id) {
                pinned.push(item);
            } else {
                rest.push(item);
            }
        }
        pinned.extend(rest);
        ranked.items = pinned;
        ranked
    }

    fn rank_recency(&self, items: &[PreparedItem]) -> RankedResults {
        let mut indexes: Vec<usize> = (0..items.len()).collect();
        // Stable ordering intentionally preserves input order when rank/frequency tie.
        indexes.sort_by(|&left, &right| {
            items[left]
                .item
                .recency_rank
                .unwrap_or(i64::MAX)
                .cmp(&items[right].item.recency_rank.unwrap_or(i64::MAX))
                .then_with(|| {
                    items[right]
                        .item
                        .frequency
                        .unwrap_or(0)
                        .cmp(&items[left].item.frequency.unwrap_or(0))
                })
        });
        let truncated = indexes.len() > MAXIMUM_RESULTS;
        RankedResults {
            items: indexes
                .into_iter()
                .take(MAXIMUM_RESULTS)
                .map(|i| items[i].item.clone())
                .collect(),
            is_truncated: truncated,
        }
    }
}

// Swift localizedStandardCompare is locale-aware and numeric-aware. This
// deterministic natural, case-insensitive comparator reproduces its relevant
// ordering for ordinary labels, while preserving original order for equal keys.
/// One numeric run's significant digits, leading zeros skipped, without
/// building the concatenated string the comparison needs.
fn significant_digits(
    graphemes: &[String],
    range: std::ops::Range<usize>,
) -> impl Iterator<Item = char> + '_ {
    graphemes[range]
        .iter()
        .flat_map(|grapheme| grapheme.chars())
        .skip_while(|c| *c == '0')
}

fn localized_standard_cmp_graphemes(aa: &[String], bb: &[String]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < aa.len() && j < bb.len() {
        if aa[i].chars().all(|c| c.is_ascii_digit()) && bb[j].chars().all(|c| c.is_ascii_digit()) {
            let ie = (i..aa.len())
                .find(|&k| !aa[k].chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(aa.len());
            let je = (j..bb.len())
                .find(|&k| !bb[k].chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(bb.len());
            let an_len = significant_digits(aa, i..ie).count();
            let bn_len = significant_digits(bb, j..je).count();
            let ord = an_len
                .cmp(&bn_len)
                .then_with(|| significant_digits(aa, i..ie).cmp(significant_digits(bb, j..je)));
            if ord != Ordering::Equal {
                return ord;
            }
            i = ie;
            j = je;
            continue;
        }
        let ord = aa[i].cmp(&bb[j]);
        if ord != Ordering::Equal {
            return ord;
        }
        i += 1;
        j += 1;
    }
    aa.len().cmp(&bb.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::object_search::ObjectRecord;

    #[test]
    fn object_catalog_items_search_by_kind_name_and_owner_and_preserve_targets() {
        let objects = vec![
            ObjectRecord {
                kind: "TABLE".into(),
                schema: "tenant".into(),
                name: "events".into(),
                owner_table: None,
                qualified_name: "`tenant`.`events`".into(),
            },
            ObjectRecord {
                kind: "TRIGGER".into(),
                schema: "tenant".into(),
                name: "trg_audit".into(),
                owner_table: Some("events".into()),
                qualified_name: "`tenant`.`trg_audit`".into(),
            },
        ];
        let rows = object_catalog_items("p", "tenant", &objects);
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows[0].target, ObjectTarget::Table { .. }));
        assert!(matches!(rows[1].target, ObjectTarget::Source { .. }));
        assert_eq!(rows[0].item.title, "events");
        assert!(rows[1]
            .item
            .search_text
            .as_deref()
            .is_some_and(|text| text.contains("TRIGGER")
                && text.contains("trg_audit")
                && text.contains("events")));

        let ranked = Model::default().rank(
            &rows.iter().map(|row| row.item.clone()).collect::<Vec<_>>(),
            "trg",
        );
        assert_eq!(ranked.items.len(), 1);
        assert_eq!(ranked.items[0].title, "trg_audit");
    }

    fn item(title: &str, rank: Option<i64>, freq: Option<i64>) -> Item {
        Item {
            id: title.into(),
            title: title.into(),
            subtitle: None,
            destination: Destination::Action(Action::NewTab),
            recency_rank: rank,
            frequency: freq,
            search_text: None,
        }
    }
    #[test]
    fn object_prefix_enters_and_exits_the_objects_layer() {
        assert_eq!(
            Query::parse("obj:trg", &Layer::Default),
            Query {
                layer: Layer::Objects,
                text: "trg".into()
            }
        );
        assert_eq!(
            Query::parse("OBJ:view", &Layer::Default).layer,
            Layer::Objects
        );
        assert_eq!(
            Query::parse("", &Layer::Objects),
            Query {
                layer: Layer::Objects,
                text: String::new()
            }
        );
        // Bare prefix is the kill switch: it never enters an empty layer.
        assert_eq!(
            Query::parse("obj:", &Layer::Default),
            Query {
                layer: Layer::Default,
                text: String::new()
            }
        );
        assert_eq!(Query::exit(&Layer::Objects), Some(Layer::Default));
        assert_eq!(Layer::Objects.label(), "Objects");
        assert_eq!(
            Item::action(Action::RefreshObjectCatalog).destination,
            Destination::Action(Action::RefreshObjectCatalog)
        );
    }

    #[test]
    fn prefixes_and_back_navigation_match_swift() {
        assert_eq!(
            Query::parse("db:tenant", &Layer::Default),
            Query {
                layer: Layer::Databases,
                text: "tenant".into()
            }
        );
        assert_eq!(
            Query::parse("DB:", &Layer::Default),
            Query {
                layer: Layer::Default,
                text: String::new()
            }
        );
        assert_eq!(
            Query::parse("Connection:prod", &Layer::Default).layer,
            Layer::Connections
        );
        assert_eq!(Query::parse("conn:p", &Layer::Default).text, "p");
        assert_eq!(
            Query::parse(">refre", &Layer::Default).layer,
            Layer::Actions
        );
        assert_eq!(
            Query::parse("", &Layer::Actions),
            Query {
                layer: Layer::Actions,
                text: String::new()
            }
        );
        assert_eq!(
            Query::parse(
                ">anything",
                &Layer::Tables {
                    database: Database {
                        profile_id: "p".into(),
                        name: "d".into()
                    }
                }
            )
            .layer,
            Layer::Tables {
                database: Database {
                    profile_id: "p".into(),
                    name: "d".into()
                }
            }
        );
        let db = Database {
            profile_id: "p".into(),
            name: "d".into(),
        };
        assert_eq!(
            Query::exit(&Layer::BrowseTables { database: db }),
            Some(Layer::BrowseDatabases {
                profile_id: "p".into()
            })
        );
    }
    #[test]
    fn ranks_by_score_then_recency_then_frequency_and_caps() {
        let model = Model;
        let items = vec![
            item("payments_history", Some(5), None),
            item("events", Some(3), Some(1)),
            item("event_log", Some(0), Some(9)),
        ];
        assert_eq!(model.rank(&items, "ev").items[0].title, "events");
        let tied = vec![
            item("tenant_c", Some(7), Some(99)),
            item("tenant_a", Some(4), Some(2)),
            item("tenant_b", Some(4), Some(8)),
        ];
        assert_eq!(
            model
                .rank(&tied, "tenant_")
                .items
                .iter()
                .map(|x| x.title.as_str())
                .collect::<Vec<_>>(),
            ["tenant_b", "tenant_a", "tenant_c"]
        );
        let bulk: Vec<_> = (0..70)
            .map(|i| item(&format!("table_{i}"), None, None))
            .collect();
        let result = model.rank(&bulk, "table_");
        assert_eq!(result.items.len(), 50);
        assert!(result.is_truncated);
    }
    #[test]
    fn empty_query_preserves_recency_frequency_stability() {
        let values = vec![
            item("old", Some(9), None),
            item("new", Some(0), None),
            item("unknown", None, None),
            item("unknown2", None, None),
        ];
        assert_eq!(
            Model
                .rank(&values, "")
                .items
                .iter()
                .map(|x| x.title.as_str())
                .collect::<Vec<_>>(),
            ["new", "old", "unknown", "unknown2"]
        );
        let extreme = vec![
            item("low", Some(0), Some(i64::MIN)),
            item("high", Some(0), Some(i64::MAX)),
        ];
        assert_eq!(
            Model
                .rank(&extreme, " ")
                .items
                .iter()
                .map(|x| x.title.as_str())
                .collect::<Vec<_>>(),
            ["high", "low"]
        );
    }
    #[test]
    fn fuzzy_matching_and_highlight_ranges_are_unicode_safe() {
        let target = "é🌍é";
        let found = fuzzy_match("🌍é", target).unwrap();
        assert_eq!(found.matched_indexes, [1, 2]);
        let ranges = matched_byte_ranges(target, &found.matched_indexes);
        assert_eq!(&target[ranges[0].clone()], "🌍é");
        assert!(fuzzy_match("zz", target).is_none());
        assert_eq!(
            matched_byte_ranges("a👩‍💻b", &[1, 0, 1, 99]),
            vec![0.."a👩‍💻".len()]
        );
    }
    #[test]
    fn extras_are_matched_and_duplicate_ids_are_not_silently_removed() {
        let mut a = item("table", Some(0), None);
        a.search_text = Some("prod tenant table".into());
        let mut b = a.clone();
        b.id = "same-id".into();
        a.id = "same-id".into();
        let r = Model.rank(&[a, b], "prod");
        assert_eq!(r.items.len(), 2);
        assert_eq!(Action::ALL.len(), 26);
        assert_eq!(Item::action(Action::RefreshPage).id, "action:refreshPage");
        assert_eq!(
            Item::action(Action::ProfileColumnData).id,
            "action:profileColumnData"
        );
        let db = Database {
            profile_id: "p".into(),
            name: "tenant".into(),
        };
        let table = Table {
            database: db.clone(),
            name: "events".into(),
        };
        assert_eq!(db.identity(), "p:tenant");
        assert_eq!(table.identity(), "p:tenant:events");
        assert_eq!(
            Item::database(db.clone(), "browse-db:").id,
            "browse-db:p:tenant"
        );
        assert_eq!(
            Item::table(table, "browse-table:", None).id,
            "browse-table:p:tenant:events"
        );
    }

    #[test]
    fn actions_are_ordered_by_group_and_catalogued_chords_resolve() {
        let groups: Vec<Group> = Action::ALL.iter().map(|action| action.group()).collect();
        let mut sorted = groups.clone();
        sorted.sort();
        assert_eq!(groups, sorted, "Action::ALL keeps the fixed group order");
        for action in Action::ALL {
            if let Some(name) = action.catalog_action() {
                assert!(
                    crate::keybind_catalog::chord_labels(name).is_some(),
                    "{name} is listed as a palette chord but missing from the catalog"
                );
            }
        }
    }

    #[test]
    fn duplicate_ids_are_preserved_and_empty_query_ties_keep_input_order() {
        let mut first = item("first", None, None);
        let mut second = item("second", None, None);
        first.id = "duplicate".into();
        second.id = "duplicate".into();
        let result = Model.rank(&[first, second], "");
        assert_eq!(
            result
                .items
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn rank_ties_break_by_natural_title_and_stay_stable_for_identical_titles() {
        let mut tied = vec![
            item("table_10", Some(5), Some(1)),
            item("table_2", Some(5), Some(1)),
            item("table_1", Some(5), Some(1)),
            item("table_2", Some(5), Some(1)),
        ];
        // Identical search text gives every item the same score; identical
        // recency/frequency then leave the natural title as the final tiebreak.
        for (index, entry) in tied.iter_mut().enumerate() {
            entry.search_text = Some("needle".into());
            entry.id = format!("dup-{index}");
        }
        let ranked = Model.rank(&tied, "needle");
        assert_eq!(
            ranked
                .items
                .iter()
                .map(|entry| (entry.title.as_str(), entry.id.as_str()))
                .collect::<Vec<_>>(),
            [
                ("table_1", "dup-2"),
                ("table_2", "dup-1"),
                ("table_2", "dup-3"),
                ("table_10", "dup-0"),
            ]
        );
    }

    #[test]
    #[ignore = "reports allocation counts and timings; run with --ignored --nocapture"]
    fn ranking_five_thousand_items_benchmark() {
        let items: Vec<Item> = (0..5_000)
            .map(|index| item(&format!("table_{index:05}"), None, None))
            .collect();
        let prepared: Vec<PreparedItem> = items.iter().cloned().map(PreparedItem::new).collect();
        let query = "table_1234";
        let _ = Model.rank(&items, query);
        let _ = Model.rank_prepared(&prepared, query);
        let (_, unprepared_allocations) = crate::test_alloc::count(|| Model.rank(&items, query));
        let (_, prepared_allocations) =
            crate::test_alloc::count(|| Model.rank_prepared(&prepared, query));
        const RUNS: usize = 20;
        let started = std::time::Instant::now();
        for _ in 0..RUNS {
            let _ = Model.rank_prepared(&prepared, query);
        }
        let prepared_elapsed = started.elapsed() / RUNS as u32;
        let started = std::time::Instant::now();
        for _ in 0..RUNS {
            let _ = Model.rank(&items, query);
        }
        let unprepared_elapsed = started.elapsed() / RUNS as u32;
        println!(
            "5k items · one keystroke: {unprepared_allocations} allocations, {unprepared_elapsed:?} per rank (prepares every item)"
        );
        println!(
            "5k items · one keystroke: {prepared_allocations} allocations, {prepared_elapsed:?} per rank (prepared items)"
        );
    }

    #[test]
    fn pinned_promote_to_front_without_reordering_the_rest() {
        let model = Model;
        let tables = [
            ("zebra", "table:profile:db:zebra"),
            ("alpha", "table:profile:db:alpha"),
            ("middle", "table:profile:db:middle"),
        ];
        let items = tables.map(|(name, id)| Item {
            id: id.into(),
            title: name.into(),
            subtitle: None,
            destination: Destination::Table(Table {
                database: Database {
                    profile_id: "profile".into(),
                    name: "db".into(),
                },
                name: name.into(),
            }),
            recency_rank: None,
            frequency: None,
            search_text: None,
        });

        let items: Vec<PreparedItem> = items.into_iter().map(PreparedItem::new).collect();
        let plain = model.rank_prepared(&items, "");
        let pinned: HashSet<String> = ["table:profile:db:middle".to_owned()].into_iter().collect();
        let promoted = model.rank_promoting_pins(&items, "", &pinned);
        assert_eq!(promoted.items.len(), plain.items.len());
        assert_eq!(promoted.items[0].id, "table:profile:db:middle");
        assert_eq!(
            promoted.items[1..]
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            plain
                .items
                .iter()
                .filter(|i| !pinned.contains(&i.id))
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>()
        );

        let none: HashSet<String> = HashSet::new();
        assert_eq!(model.rank_promoting_pins(&items, "", &none), plain);
    }
}
