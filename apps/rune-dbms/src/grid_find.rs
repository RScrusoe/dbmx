//! Bounded, view-only find helpers for the currently loaded grid page.
//!
//! The caller supplies the strings exactly as displayed in the grid. This is
//! intentional: find highlights rendered cell text (including display-only
//! placeholders or truncation markers), while copy/edit must continue to use
//! the grid's raw value API. Match row coordinates refer to the original page,
//! not to a filtered/lensed row list. No database or browse state is touched.

use std::collections::{BTreeSet, HashSet};

/// One case-insensitive hit in source page coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridFindMatch {
    pub row: usize,
    pub column: usize,
}

/// Return row-major cell hits for a trimmed, non-empty query.
///
/// Input is one already-bounded page projection, not an arbitrary data source.
/// Matching is Unicode-aware through Rust's lowercase expansion and preserves
/// Swift's case-insensitive substring behavior for ordinary and expanding
/// lowercase mappings.
pub fn matches(display_texts: &[Vec<String>], query: &str) -> Vec<GridFindMatch> {
    let needle = query.trim_matches(char::is_whitespace);
    if needle.is_empty() {
        return Vec::new();
    }
    let needle = lowercase(needle);
    display_texts
        .iter()
        .enumerate()
        .flat_map(|(row, texts)| {
            texts.iter().enumerate().filter_map({
                let needle = needle.as_str();
                move |(column, text)| {
                    lowercase(text)
                        .contains(needle)
                        .then_some(GridFindMatch { row, column })
                }
            })
        })
        .collect()
}

fn lowercase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// Source rows with at least one hit, in first-match order (normally page
/// order because [`matches`] returns row-major coordinates).
pub fn visible_source_indices(matches: &[GridFindMatch]) -> Vec<usize> {
    let mut seen = HashSet::new();
    let mut visible = Vec::new();
    for hit in matches {
        if seen.insert(hit.row) {
            visible.push(hit.row);
        }
    }
    visible
}

/// Convert source-page selection into filtered-grid selection. Stale source
/// indexes are dropped rather than clamped onto another row.
pub fn visible_selection(source_selection: &[usize], source_indices: &[usize]) -> Vec<usize> {
    let selected = source_selection.iter().copied().collect::<HashSet<_>>();
    source_indices
        .iter()
        .enumerate()
        .filter_map(|(visible, source)| selected.contains(source).then_some(visible))
        .collect()
}

/// Convert filtered-grid selection back to source-page coordinates. Invalid
/// visible indexes are ignored.
pub fn source_selection(visible_selection: &[usize], source_indices: &[usize]) -> Vec<usize> {
    visible_selection
        .iter()
        .filter_map(|&visible| source_indices.get(visible).copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Find pill text: current match position (1-based), total, or empty/no-match.
pub fn count_text(current: usize, total: usize, query: &str) -> String {
    if query.trim_matches(char::is_whitespace).is_empty() {
        return String::new();
    }
    if total == 0 {
        return "No matches".to_owned();
    }
    format!("{} of {total}", current.min(total - 1) + 1)
}

/// Next match with wraparound. An empty match list stays at index zero.
pub fn next_index(after: usize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let current = after % count;
    if current == count - 1 {
        0
    } else {
        current + 1
    }
}

/// Previous match with wraparound. An empty match list stays at index zero.
pub fn previous_index(before: usize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let current = before % count;
    if current == 0 {
        count - 1
    } else {
        current - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts() -> Vec<Vec<String>> {
        [
            ["Apple", "red"],
            ["banana", "Yellow"],
            ["CHERRY", "red delicious"],
        ]
        .into_iter()
        .map(|row| row.into_iter().map(str::to_owned).collect())
        .collect()
    }

    #[test]
    fn blank_query_matches_nothing_and_matching_is_trimmed_case_insensitive_row_major() {
        let texts = texts();
        assert!(matches(&texts, "").is_empty());
        assert!(matches(&texts, " \n\t ").is_empty());
        assert!(matches(&[], "a").is_empty());
        assert_eq!(
            matches(&texts, "  cherry  "),
            vec![GridFindMatch { row: 2, column: 0 }]
        );
        assert_eq!(
            matches(&texts, "red"),
            vec![
                GridFindMatch { row: 0, column: 1 },
                GridFindMatch { row: 2, column: 1 }
            ]
        );
        assert_eq!(
            matches(&texts, "AN"),
            vec![GridFindMatch { row: 1, column: 0 }]
        );
    }

    #[test]
    fn matching_uses_rendered_text_not_raw_values() {
        // A caller can pass a rendered truncation marker or placeholder; this
        // helper only sees that display projection, never the raw cell value.
        let rendered = vec![vec!["long preview …".to_owned(), "<NULL>".to_owned()]];
        assert_eq!(
            matches(&rendered, "preview"),
            vec![GridFindMatch { row: 0, column: 0 }]
        );
        assert_eq!(
            matches(&rendered, "null"),
            vec![GridFindMatch { row: 0, column: 1 }]
        );
    }

    #[test]
    fn visible_source_rows_deduplicate_and_preserve_noncontiguous_source_coordinates() {
        let hits = [
            GridFindMatch { row: 7, column: 1 },
            GridFindMatch { row: 2, column: 0 },
            GridFindMatch { row: 7, column: 0 },
        ];
        let sources = visible_source_indices(&hits);
        assert_eq!(sources, vec![7, 2]);
        assert_eq!(visible_selection(&[2, 4, 7], &sources), vec![0, 1]);
        assert_eq!(visible_selection(&[4], &sources), Vec::<usize>::new());
        assert_eq!(source_selection(&[0, 1, 9], &sources), vec![2, 7]);
        assert_eq!(source_selection(&[0, 0], &sources), vec![7]);
    }

    #[test]
    fn counter_and_navigation_match_swift_wraparound_rules() {
        assert_eq!(count_text(0, 0, ""), "");
        assert_eq!(count_text(0, 0, "x"), "No matches");
        assert_eq!(count_text(0, 9, "x"), "1 of 9");
        assert_eq!(count_text(8, 9, "x"), "9 of 9");
        assert_eq!(count_text(40, 9, "x"), "9 of 9");
        assert_eq!(next_index(0, 3), 1);
        assert_eq!(next_index(2, 3), 0);
        assert_eq!(previous_index(0, 3), 2);
        assert_eq!(previous_index(1, 3), 0);
        assert_eq!(next_index(usize::MAX, 0), 0);
        assert_eq!(previous_index(usize::MAX, 0), 0);
    }
}
