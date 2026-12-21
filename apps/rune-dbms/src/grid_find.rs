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
    matches_rows(display_texts.iter().map(Vec::as_slice), query)
}

/// Same row-major matching as [`matches`], over borrowed cell rows so callers
/// with a page already in memory do not clone every display string per query.
/// Cells may be any borrowed string handle (`String`, `Rc<str>`, ...).
pub fn matches_rows<'a, T: AsRef<str> + 'a>(
    rows: impl IntoIterator<Item = &'a [T]>,
    query: &str,
) -> Vec<GridFindMatch> {
    matched_rows(rows, query, None)
}

/// Matching restricted to visible source columns. Hit coordinates stay in source
/// space so grid highlighting, copy/export and inspector indices keep agreeing.
/// `visible_columns` is expected in ascending source order.
pub fn matches_rows_visible<'a, T: AsRef<str> + 'a>(
    rows: impl IntoIterator<Item = &'a [T]>,
    query: &str,
    visible_columns: &[usize],
) -> Vec<GridFindMatch> {
    matched_rows(rows, query, Some(visible_columns))
}

fn matched_rows<'a, T: AsRef<str> + 'a>(
    rows: impl IntoIterator<Item = &'a [T]>,
    query: &str,
    visible_columns: Option<&[usize]>,
) -> Vec<GridFindMatch> {
    let needle = query.trim_matches(char::is_whitespace);
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if needle.is_ascii() {
        let folded = needle.to_ascii_lowercase();
        for (row, cells) in rows.into_iter().enumerate() {
            match visible_columns {
                None => {
                    for (column, text) in cells.iter().enumerate() {
                        if ascii_contains(text.as_ref(), &folded) {
                            hits.push(GridFindMatch { row, column });
                        }
                    }
                }
                Some(columns) => {
                    for &column in columns {
                        if let Some(text) = cells.get(column) {
                            if ascii_contains(text.as_ref(), &folded) {
                                hits.push(GridFindMatch { row, column });
                            }
                        }
                    }
                }
            }
        }
    } else {
        let folded = lowercase(needle);
        for (row, cells) in rows.into_iter().enumerate() {
            match visible_columns {
                None => {
                    for (column, text) in cells.iter().enumerate() {
                        if lowercase(text.as_ref()).contains(folded.as_str()) {
                            hits.push(GridFindMatch { row, column });
                        }
                    }
                }
                Some(columns) => {
                    for &column in columns {
                        if let Some(text) = cells.get(column) {
                            if lowercase(text.as_ref()).contains(folded.as_str()) {
                                hits.push(GridFindMatch { row, column });
                            }
                        }
                    }
                }
            }
        }
    }
    hits
}

/// Byte ranges of every non-overlapping case-insensitive occurrence of
/// `query` in `text`, in source coordinates. The lowercase expansion can change
/// byte lengths (`İ` -> `i̇`), so a folded haystack keeps a per-byte map back to
/// the source, exactly like the cell editor's find.
pub fn match_ranges(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let needle = query.trim_matches(char::is_whitespace).to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut haystack = String::new();
    let mut source_offsets = vec![0; 1];
    for (source_start, character) in text.char_indices() {
        let source_end = source_start + character.len_utf8();
        let lowered = character.to_lowercase().to_string();
        if let Some(last) = source_offsets.last_mut() {
            *last = source_start;
        }
        haystack.push_str(&lowered);
        for _ in lowered.bytes() {
            source_offsets.push(source_start);
        }
        if let Some(last) = source_offsets.last_mut() {
            *last = source_end;
        }
    }
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while cursor <= haystack.len() {
        let Some(offset) = haystack[cursor..].find(&needle) else {
            break;
        };
        let start = cursor + offset;
        let end = start + needle.len();
        if let (Some(&source_start), Some(&source_end)) =
            (source_offsets.get(start), source_offsets.get(end))
        {
            ranges.push(source_start..source_end);
        }
        cursor = start + needle.len().max(1);
    }
    ranges
}

fn lowercase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// ASCII text folds byte-for-byte; only non-ASCII text needs the allocating
/// Unicode lowercase path (which can expand characters, e.g. `İ` -> `i̇`).
fn ascii_contains(text: &str, folded_ascii_needle: &str) -> bool {
    if text.is_ascii() {
        let needle = folded_ascii_needle.as_bytes();
        text.as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
    } else {
        lowercase(text).contains(folded_ascii_needle)
    }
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
        return "0 / 0".to_owned();
    }
    format!("{} / {total}", current.min(total - 1) + 1)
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
    fn borrowed_row_matching_agrees_with_deeply_copied_display_texts() {
        let texts = texts();
        let borrowed = texts.iter().map(Vec::as_slice);
        for query in ["", " \n\t ", "cherry", "RED", "red delicious", "z"] {
            assert_eq!(
                matches(&texts, query),
                matches_rows(borrowed.clone(), query)
            );
        }
    }

    #[test]
    fn visible_column_matching_keeps_source_coordinates_and_hides_excluded_hits() {
        let rows = vec![
            vec!["Apple".to_owned(), "red".to_owned(), "green".to_owned()],
            vec![
                "banana".to_owned(),
                "Yellow".to_owned(),
                "red delicious".to_owned(),
            ],
        ];
        let borrowed = || rows.iter().map(Vec::as_slice);
        let visible = [0usize, 2usize];
        assert_eq!(
            matches_rows_visible(borrowed(), "red", &visible),
            vec![GridFindMatch { row: 1, column: 2 }],
            "the hit keeps its source column, not its visible position",
        );
        assert_eq!(
            matches_rows_visible(borrowed(), "RED", &visible),
            matches_rows_visible(borrowed(), "red", &visible),
        );
        assert!(matches_rows_visible(borrowed(), "yellow", &visible).is_empty());
        assert!(matches_rows_visible(borrowed(), "red", &[]).is_empty());
        assert_eq!(
            matches_rows_visible(borrowed(), "red", &[0, 1, 2]),
            matches(&rows, "red"),
        );
        let unicode = vec!["İSTANBUL".to_owned(), "x".to_owned()];
        assert_eq!(
            matches_rows_visible(std::iter::once(unicode.as_slice()), "stan", &[0]),
            vec![GridFindMatch { row: 0, column: 0 }],
        );
        assert!(matches_rows_visible(std::iter::once(unicode.as_slice()), "stan", &[1]).is_empty());
    }

    #[test]
    fn ascii_fast_path_preserves_unicode_case_insensitive_substrings() {
        let rows: Vec<Vec<String>> = vec![
            vec!["İSTANBUL".to_owned()], // U+0130 lowercases to "i̇"
            vec!["Kelvin".to_owned()],   // U+212A lowercases to "k"
            vec!["STRASSE".to_owned()],
        ];
        let borrowed = rows.iter().map(Vec::as_slice);
        assert_eq!(
            matches_rows(borrowed, "stan"),
            vec![GridFindMatch { row: 0, column: 0 }]
        );
        assert_eq!(
            matches(&rows, "kelvin"),
            vec![GridFindMatch { row: 1, column: 0 }]
        );
        assert_eq!(
            matches(&rows, "strasse"),
            vec![GridFindMatch { row: 2, column: 0 }]
        );
    }

    #[test]
    fn match_ranges_find_every_case_insensitive_run_in_one_cell() {
        // Multi-match in one cell keeps source byte coordinates.
        assert_eq!(match_ranges("payment payment", "PAY"), vec![0..3, 8..11]);
        assert_eq!(match_ranges("invoice.created", "ATE"), vec![11..14]);
        // Non-overlapping, left to right.
        assert_eq!(match_ranges("aaaa", "aa"), vec![0..2, 2..4]);
        // Empty or whitespace query never highlights.
        assert!(match_ranges("anything", "").is_empty());
        assert!(match_ranges("anything", "  ").is_empty());
        // No match.
        assert!(match_ranges("abc", "z").is_empty());
        // Unicode lowercase expansion still maps back to source bytes.
        assert_eq!(match_ranges("İSTANBUL", "stan"), vec![2..6]);
    }

    #[test]
    fn counter_and_navigation_match_swift_wraparound_rules() {
        assert_eq!(count_text(0, 0, ""), "");
        assert_eq!(count_text(0, 0, "x"), "0 / 0");
        assert_eq!(count_text(0, 9, "x"), "1 / 9");
        assert_eq!(count_text(8, 9, "x"), "9 / 9");
        assert_eq!(count_text(40, 9, "x"), "9 / 9");
        assert_eq!(next_index(0, 3), 1);
        assert_eq!(next_index(2, 3), 0);
        assert_eq!(previous_index(0, 3), 2);
        assert_eq!(previous_index(1, 3), 0);
        assert_eq!(next_index(usize::MAX, 0), 0);
        assert_eq!(previous_index(usize::MAX, 0), 0);
    }
}
