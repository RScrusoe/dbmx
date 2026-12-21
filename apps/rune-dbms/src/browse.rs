//! Bounded browse controls and process-only per-table UI state.
use crate::filter_editor::FilterRowDraft;
use my_dbms_ffi::{BrowsePageSize, PrimaryKeyValueInput, TableFilterInput, TableSortInput};
use std::borrow::Cow;
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;

pub const MAX_UI_SESSIONS: usize = 10;
pub const MAX_CATALOG_SEARCH_CHARS: usize = 256;

/// Route for the next page fetch. `Keyset` is a one-shot intent consumed by the
/// request builder; `Offset` keeps the existing OFFSET path for every other
/// navigation. The decision is process-only and never persisted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PageFetchMode {
    #[default]
    Offset,
    Keyset,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowseState {
    pub offset: u64,
    pub page_size: BrowsePageSize,
    pub filters: Vec<TableFilterInput>,
    pub filter_draft: Vec<FilterRowDraft>,
    /// The filter draft differed from the applied filters when this state was
    /// stashed. A hidden tab keeps its draft here, so closing it can still warn.
    pub draft_dirty: bool,
    pub sort: Option<TableSortInput>,
    /// Ordered secondary database sort keys, after `sort`, in priority order.
    /// Process-lifetime per-tab state: saved with the UI session and dropped on
    /// tab close or app exit. Never written to the durable browse preference.
    pub secondary_sorts: Vec<TableSortInput>,
    pub local_sort_enabled: bool,
    pub local_sort: Option<TableSortInput>,
    pub widths: Vec<(String, f32)>,
    pub selected_row: Option<String>,
    /// Row identity whose inspector was open when this session was stashed.
    /// Returning to the tab reopens the inspector only for that same row.
    pub inspected_row: Option<String>,
    /// Continuation cursor from the last keyset page, carried per tab in memory
    /// so a sequential Next and a revisit both reuse the retained Rust session.
    pub keyset_cursor: Option<Vec<PrimaryKeyValueInput>>,
    pub fetch_mode: PageFetchMode,
    /// Local in-flight flag for a filter-driven reload. Unlike the global
    /// `loading` flag this never swaps the mounted grid for a full-page pane;
    /// it only mounts the thin progress strip under the filter editor.
    pub filter_loading: bool,
}

impl Default for BrowseState {
    fn default() -> Self {
        Self {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            filter_draft: Vec::new(),
            draft_dirty: false,
            sort: None,
            secondary_sorts: Vec::new(),
            local_sort_enabled: false,
            local_sort: None,
            widths: Vec::new(),
            selected_row: None,
            inspected_row: None,
            keyset_cursor: None,
            fetch_mode: PageFetchMode::Offset,
            filter_loading: false,
        }
    }
}

/// One in-flight durable browse-sort load for a freshly opened table.
/// Process-lifetime only; never persisted and never shared across tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SortPreferenceLoad {
    pub profile: String,
    pub database: String,
    pub table: String,
    pub tab_id: String,
    pub generation: u64,
    pub refresh: bool,
}

#[derive(Default)]
pub struct UiSessions {
    items: HashMap<String, BrowseState>,
    order: Vec<String>,
}

impl UiSessions {
    pub fn get(&mut self, key: &str) -> BrowseState {
        if let Some(index) = self.order.iter().position(|item| item == key) {
            self.order.remove(index);
        }
        self.order.push(key.to_owned());
        self.items.get(key).cloned().unwrap_or_default()
    }

    /// Read a saved session without touching its LRU position.
    pub fn peek(&self, key: &str) -> Option<&BrowseState> {
        self.items.get(key)
    }

    pub fn save(&mut self, key: String, state: BrowseState) {
        if let Some(index) = self.order.iter().position(|item| item == &key) {
            self.order.remove(index);
        }
        self.order.push(key.clone());
        self.items.insert(key, state);
        while self.order.len() > MAX_UI_SESSIONS {
            if let Some(oldest) = self.order.first().cloned() {
                self.order.remove(0);
                self.items.remove(&oldest);
            }
        }
    }

    /// Drop one tab's retained state so closing tabs cannot evict a live tab's
    /// entry from the bounded LRU.
    pub fn remove(&mut self, key: &str) {
        if let Some(index) = self.order.iter().position(|item| item == key) {
            self.order.remove(index);
        }
        self.items.remove(key);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }
}

pub fn filter_catalog<'a>(items: &'a [String], query: &str) -> Vec<&'a str> {
    let lowered_query: String = query
        .chars()
        .take(MAX_CATALOG_SEARCH_CHARS)
        .flat_map(char::to_lowercase)
        .collect();
    let lowered_query = lowered_query.trim();
    let tokens: Vec<&str> = lowered_query.split_whitespace().collect();
    if tokens.is_empty() {
        return items.iter().map(String::as_str).collect();
    }

    let mut ranked: Vec<(usize, usize, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let lowered_name = lowered_catalog_name(item);
            let mut cursor = 0;
            let mut first_index = None;
            for token in &tokens {
                let relative = lowered_name.get(cursor..)?.find(token)?;
                let found = cursor + relative;
                first_index.get_or_insert(found);
                cursor = found + token.len();
            }
            let first_index = grapheme_distance(&lowered_name, first_index?);
            let prefix_tier = usize::from(!lowered_name.starts_with(lowered_query));
            Some((prefix_tier, first_index, index))
        })
        .collect();
    ranked.sort_unstable();
    ranked
        .into_iter()
        .map(|(_, _, index)| items[index].as_str())
        .collect()
}

/// Table and database catalogs are overwhelmingly lower-case ASCII identifiers.
/// Keep those names borrowed during search instead of allocating a folded copy;
/// retain Unicode lowercasing for mixed-case and non-ASCII names so matching and
/// ranking stay byte-for-byte compatible with the previous implementation.
fn lowered_catalog_name(item: &str) -> Cow<'_, str> {
    if item.is_ascii() {
        if item.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(item.to_ascii_lowercase())
        } else {
            Cow::Borrowed(item)
        }
    } else {
        Cow::Owned(item.to_lowercase())
    }
}

fn grapheme_distance(text: &str, byte_index: usize) -> usize {
    // Unicode grapheme segmentation treats CRLF as one cluster, unlike a
    // simple byte count. Quoted identifiers can contain it, so only use the
    // byte fast path when the matched prefix has no CRLF pair.
    let prefix = &text[..byte_index];
    let has_crlf = prefix.as_bytes().windows(2).any(|pair| pair == b"\r\n");
    if text.is_ascii() && !has_crlf {
        byte_index
    } else {
        prefix.graphemes(true).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{TableFilterOperator, TableSortDirection};

    #[test]
    fn table_state_restores_filters_page_size_offset_and_sort() {
        let mut sessions = UiSessions::default();
        let state = BrowseState {
            offset: 50,
            page_size: BrowsePageSize::Fifty,
            filters: vec![TableFilterInput {
                column: "state".into(),
                operator: TableFilterOperator::Equal,
                value: Some("failed".into()),
                second_value: None,
            }],
            filter_draft: Vec::new(),
            draft_dirty: false,
            sort: Some(TableSortInput {
                column: "id".into(),
                direction: TableSortDirection::Descending,
            }),
            secondary_sorts: vec![TableSortInput {
                column: "tenant_id".into(),
                direction: TableSortDirection::Ascending,
            }],
            local_sort_enabled: false,
            local_sort: None,
            widths: vec![("id".into(), 96.0)],
            selected_row: Some("pk:row-1".into()),
            inspected_row: Some("pk:row-1".into()),
            keyset_cursor: None,
            fetch_mode: PageFetchMode::Offset,
            filter_loading: false,
        };
        sessions.save("one".into(), state.clone());
        assert_eq!(sessions.get("one"), state);
    }

    #[test]
    fn secondary_sorts_are_retained_per_tab_and_never_durable() {
        let mut sessions = UiSessions::default();
        let mut with_sorts = BrowseState {
            sort: Some(TableSortInput {
                column: "tenant_id".into(),
                direction: TableSortDirection::Ascending,
            }),
            secondary_sorts: vec![
                TableSortInput {
                    column: "event_time".into(),
                    direction: TableSortDirection::Descending,
                },
                TableSortInput {
                    column: "id".into(),
                    direction: TableSortDirection::Ascending,
                },
            ],
            ..BrowseState::default()
        };
        sessions.save("tab-a|db|events".into(), with_sorts.clone());
        assert_eq!(sessions.get("tab-a|db|events"), with_sorts);

        with_sorts.secondary_sorts.clear();
        assert_eq!(
            sessions.get("tab-a|db|events").secondary_sorts,
            vec![
                TableSortInput {
                    column: "event_time".into(),
                    direction: TableSortDirection::Descending,
                },
                TableSortInput {
                    column: "id".into(),
                    direction: TableSortDirection::Ascending,
                },
            ],
            "saved per-tab state is a snapshot"
        );
        assert!(
            sessions.get("tab-b|db|events").secondary_sorts.is_empty(),
            "another tab starts with no secondary sort"
        );
    }

    #[test]
    fn keyset_cursor_and_fetch_mode_are_retained_per_table_visit() {
        let mut sessions = UiSessions::default();
        let cursor = vec![PrimaryKeyValueInput {
            column: "id".into(),
            value: "42".into(),
        }];
        let mut state = BrowseState {
            offset: 50,
            keyset_cursor: Some(cursor.clone()),
            fetch_mode: PageFetchMode::Keyset,
            ..BrowseState::default()
        };
        sessions.save("tab|db|events".into(), state.clone());
        assert_eq!(sessions.get("tab|db|events"), state);

        state.keyset_cursor = None;
        state.fetch_mode = PageFetchMode::Offset;
        assert_eq!(
            sessions.get("tab|db|events").keyset_cursor,
            Some(cursor),
            "a revisit restores the continuation cursor, not the mutated copy"
        );
    }

    #[test]
    fn retention_is_bounded_and_promotes_recent_visits() {
        let mut sessions = UiSessions::default();
        for n in 0..MAX_UI_SESSIONS {
            sessions.save(n.to_string(), BrowseState::default());
        }
        sessions.get("0");
        sessions.save("new".into(), BrowseState::default());
        assert_eq!(sessions.len(), MAX_UI_SESSIONS);
        assert_eq!(sessions.get("0"), BrowseState::default());
        assert_eq!(sessions.get("1"), BrowseState::default());
    }

    #[test]
    fn catalog_search_is_case_insensitive_and_bounded() {
        let names = vec!["audit_log".into(), "Orders".into(), "users".into()];
        assert_eq!(filter_catalog(&names, "ORD"), vec!["Orders"]);
    }

    #[test]
    fn catalog_search_matches_ordered_tokens_and_rejects_reversed_tokens() {
        let names = vec!["north_multitenant".into(), "background_workflow".into()];
        assert_eq!(filter_catalog(&names, "nor mul"), vec!["north_multitenant"]);
        assert_eq!(filter_catalog(&names, "work back"), Vec::<&str>::new());
    }

    #[test]
    fn catalog_search_ranks_whole_query_prefix_then_earliest_token_hit_stably() {
        let names = vec![
            "tenant_north_multitenant".into(),
            "north_multitenant".into(),
            "multitenant_prod".into(),
            "tenant_b".into(),
            "tenant_a".into(),
        ];
        assert_eq!(
            filter_catalog(&names[..3], "multi"),
            vec![
                "multitenant_prod",
                "north_multitenant",
                "tenant_north_multitenant"
            ]
        );
        assert_eq!(
            filter_catalog(&names[3..], "tenant"),
            vec!["tenant_b", "tenant_a"]
        );
    }

    #[test]
    fn catalog_search_handles_unicode_and_whitespace_only_queries() {
        let names = vec!["Ägency_Üser".into(), "other".into()];
        assert_eq!(filter_catalog(&names, "  ÜS  "), vec!["Ägency_Üser"]);
        assert_eq!(
            filter_catalog(&names, " \t\n "),
            vec!["Ägency_Üser", "other"]
        );
    }

    #[test]
    fn catalog_search_trims_prefix_query_and_ranks_by_grapheme_distance() {
        let names = vec!["xfoo".into(), "foo".into()];
        assert_eq!(filter_catalog(&names, "  foo  "), vec!["foo", "xfoo"]);
        let names = vec!["aafoo".into(), "éfoo".into(), "👩‍💻foo".into()];
        assert_eq!(
            filter_catalog(&names, "foo"),
            vec!["éfoo", "👩‍💻foo", "aafoo"]
        );
    }

    #[test]
    fn catalog_search_keeps_crlf_grapheme_ranking() {
        let names = vec!["a\r\nfoo".into(), "abfoo".into()];
        assert_eq!(filter_catalog(&names, "foo"), vec!["a\r\nfoo", "abfoo"]);
    }

    #[test]
    fn catalog_search_truncates_query_to_existing_character_bound() {
        let query = format!("{}tail", "x".repeat(MAX_CATALOG_SEARCH_CHARS));
        let names = vec![format!("{}target", "x".repeat(MAX_CATALOG_SEARCH_CHARS))];
        assert_eq!(filter_catalog(&names, &query), vec![names[0].as_str()]);
    }
}
