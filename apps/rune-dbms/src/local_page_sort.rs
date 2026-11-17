//! Stable, bounded sorting for a single already-loaded grid page.
//!
//! Build [`CellValue`]s from `GridState::raw_cell_value` plus the column's
//! `ColumnKind` and truncation metadata. A missing raw value is SQL NULL.
//! Sorting refuses malformed row shapes and truncated previews; it never
//! fetches data or changes the page snapshot.

use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq)]
pub enum CellValue {
    Null,
    Boolean(bool),
    Signed(i64),
    Unsigned(u64),
    Decimal(String),
    Float(f64),
    Text(String),
    Date(String),
    DateTime(String),
    Time(String),
    Bytes(Vec<u8>),
    /// A display-only preview whose omitted suffix makes local sort unsafe.
    TruncatedText(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Ascending,
    Descending,
}

pub fn can_sort_locally(rows: &[Vec<CellValue>], column: usize) -> bool {
    rows.iter().all(|row| {
        row.get(column)
            .is_some_and(|v| !matches!(v, CellValue::TruncatedText(_)))
    })
}

/// Returns source row indices, or `None` when any row lacks the column or has
/// a truncated preview. NULLs remain last in either direction; ties retain input order.
pub fn sorted_row_indexes(
    rows: &[Vec<CellValue>],
    column: usize,
    column_type: Option<&str>,
    direction: Direction,
) -> Option<Vec<usize>> {
    if !can_sort_locally(rows, column) {
        return None;
    }
    let mut decorated: Vec<(usize, SortKey)> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| (i, SortKey::new(&row[column], column_type)))
        .collect();
    decorated.sort_by(|a, b| match (&a.1.kind, &b.1.kind) {
        (KeyKind::Null, KeyKind::Null) => a.0.cmp(&b.0),
        (KeyKind::Null, _) => Ordering::Greater,
        (_, KeyKind::Null) => Ordering::Less,
        _ => {
            let ord = key_cmp(&a.1, &b.1);
            let ord = if direction == Direction::Ascending {
                ord
            } else {
                ord.reverse()
            };
            ord.then_with(|| a.0.cmp(&b.0))
        }
    });
    Some(decorated.into_iter().map(|(i, _)| i).collect())
}

pub fn is_numeric_column_type(ty: Option<&str>) -> bool {
    let Some(t) = ty else { return false };
    let t = t.to_ascii_lowercase();
    if t == "bool" || t == "boolean" || t.starts_with("tinyint(1)") {
        return false;
    }
    [
        "int", "decimal", "numeric", "float", "double", "real", "bit", "year",
    ]
    .iter()
    .any(|s| t.contains(s))
}

/// Sort key built once per row. `display` and `natural` are precomputed so the
/// O(n log n) comparisons never rebuild strings or lowercase char buffers.
struct SortKey {
    display: String,
    natural: Vec<char>,
    kind: KeyKind,
}

/// The homogeneous (same-category) comparison that `compare` used to perform
/// on a pair of raw values. Cross-category pairs fall back to natural display
/// ordering, exactly as before.
enum KeyKind {
    Null,
    Boolean(bool),
    Numeric,
    Float(f64),
    Date,
    DateTime,
    Time,
    Bytes(Vec<u8>),
    Text,
}

impl SortKey {
    fn new(value: &CellValue, ty: Option<&str>) -> Self {
        let display = display(value);
        let natural = lowercase_chars(&display);
        let kind = match value {
            CellValue::Null => KeyKind::Null,
            CellValue::Boolean(x) => KeyKind::Boolean(*x),
            CellValue::Signed(_) | CellValue::Unsigned(_) | CellValue::Decimal(_) => {
                KeyKind::Numeric
            }
            CellValue::Text(_) if is_numeric_column_type(ty) => KeyKind::Numeric,
            CellValue::Float(x) => KeyKind::Float(*x),
            CellValue::Date(_) => KeyKind::Date,
            CellValue::DateTime(_) => KeyKind::DateTime,
            CellValue::Time(_) => KeyKind::Time,
            CellValue::Bytes(x) => KeyKind::Bytes(x.clone()),
            CellValue::Text(_) | CellValue::TruncatedText(_) => KeyKind::Text,
        };
        Self {
            display,
            natural,
            kind,
        }
    }
}

fn key_cmp(a: &SortKey, b: &SortKey) -> Ordering {
    match (&a.kind, &b.kind) {
        (KeyKind::Boolean(x), KeyKind::Boolean(y)) => x.cmp(y),
        (KeyKind::Numeric, KeyKind::Numeric) => decimal_cmp(&a.display, &b.display)
            .unwrap_or_else(|| natural_cmp(&a.natural, &b.natural)),
        (KeyKind::Float(x), KeyKind::Float(y)) => match (x.is_nan(), y.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        },
        (KeyKind::Date, KeyKind::Date)
        | (KeyKind::DateTime, KeyKind::DateTime)
        | (KeyKind::Time, KeyKind::Time) => a.display.cmp(&b.display),
        (KeyKind::Bytes(x), KeyKind::Bytes(y)) => x.cmp(y),
        _ => natural_cmp(&a.natural, &b.natural),
    }
}

fn display(v: &CellValue) -> String {
    match v {
        CellValue::Null => String::new(),
        CellValue::Boolean(x) => x.to_string(),
        CellValue::Signed(x) => x.to_string(),
        CellValue::Unsigned(x) => x.to_string(),
        CellValue::Decimal(x)
        | CellValue::Text(x)
        | CellValue::Date(x)
        | CellValue::DateTime(x)
        | CellValue::Time(x)
        | CellValue::TruncatedText(x) => x.clone(),
        CellValue::Float(x) => x.to_string(),
        CellValue::Bytes(x) => x.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

#[cfg(test)]
thread_local! {
    static LOWERCASE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn lowercase_chars(s: &str) -> Vec<char> {
    #[cfg(test)]
    LOWERCASE_CALLS.with(|c| c.set(c.get() + 1));
    s.chars().flat_map(char::to_lowercase).collect()
}

// Decimal magnitude representation avoids conversion through f64 and handles
// arbitrary precision integer/decimal strings and scientific notation.
fn decimal_parts(s: &str) -> Option<(bool, String, i64)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, s) = if let Some(x) = s.strip_prefix('-') {
        (true, x)
    } else {
        (false, s.strip_prefix('+').unwrap_or(s))
    };
    let (mant, exp) = if let Some(i) = s.find(['e', 'E']) {
        (&s[..i], s[i + 1..].parse::<i64>().ok()?)
    } else {
        (s, 0)
    };
    let mut digits = String::new();
    let mut frac = 0i64;
    let mut dot = false;
    for c in mant.chars() {
        if c == '.' && !dot {
            dot = true;
            continue;
        }
        if !c.is_ascii_digit() {
            return None;
        }
        if dot {
            frac += 1
        }
        digits.push(c);
    }
    if digits.is_empty() {
        return None;
    }
    let first = digits.find(|c| c != '0');
    if first.is_none() {
        return Some((false, "0".into(), 0));
    }
    digits.drain(..first.unwrap());
    let mut exponent = exp.checked_sub(frac)?;
    while digits.ends_with('0') {
        digits.pop();
        exponent = exponent.checked_add(1)?;
    }
    Some((neg, digits, exponent))
}
fn decimal_cmp(a: &str, b: &str) -> Option<Ordering> {
    let (an, ad, ae) = decimal_parts(a)?;
    let (bn, bd, be) = decimal_parts(b)?;
    if ad == "0" && bd == "0" {
        return Some(Ordering::Equal);
    }
    if an != bn {
        return Some(if an {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    // Zero has no meaningful magnitude exponent. Compare it before decimal
    // digit positions, otherwise 0 incorrectly sorts above fractions like 0.1.
    if ad == "0" {
        return Some(Ordering::Less);
    }
    if bd == "0" {
        return Some(Ordering::Greater);
    }
    let mag = ae
        .checked_add(ad.len() as i64)?
        .cmp(&be.checked_add(bd.len() as i64)?)
        .then_with(|| {
            let n = ad.len().max(bd.len());
            let aa = format!("{ad}{:0<width$}", "", width = n - ad.len());
            let bb = format!("{bd}{:0<width$}", "", width = n - bd.len());
            aa.cmp(&bb)
        });
    Some(if an { mag.reverse() } else { mag })
}

fn natural_cmp(x: &[char], y: &[char]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < x.len() && j < y.len() {
        if x[i].is_ascii_digit() && y[j].is_ascii_digit() {
            let (mut ie, mut je) = (i, j);
            while ie < x.len() && x[ie].is_ascii_digit() {
                ie += 1
            }
            while je < y.len() && y[je].is_ascii_digit() {
                je += 1
            }
            let (mut iz, mut jz) = (i, j);
            while iz < ie && x[iz] == '0' {
                iz += 1
            }
            while jz < je && y[jz] == '0' {
                jz += 1
            }
            let ord = (ie - iz)
                .cmp(&(je - jz))
                .then_with(|| x[iz..ie].cmp(&y[jz..je]));
            if ord != Ordering::Equal {
                return ord;
            }
            i = ie;
            j = je;
        } else {
            let c = x[i].cmp(&y[j]);
            if c != Ordering::Equal {
                return c;
            }
            i += 1;
            j += 1
        }
    }
    (x.len() - i).cmp(&(y.len() - j))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rows(v: Vec<CellValue>) -> Vec<Vec<CellValue>> {
        v.into_iter().map(|x| vec![x]).collect()
    }
    fn order(v: Vec<CellValue>, ty: Option<&str>, d: Direction) -> Option<Vec<usize>> {
        sorted_row_indexes(&rows(v), 0, ty, d)
    }
    #[test]
    fn null_stable_and_last_both_ways() {
        let v = vec![
            CellValue::Text("b".into()),
            CellValue::Null,
            CellValue::Text("a".into()),
        ];
        assert_eq!(
            order(v.clone(), None, Direction::Ascending),
            Some(vec![2, 0, 1])
        );
        assert_eq!(order(v, None, Direction::Descending), Some(vec![0, 2, 1]));
    }
    #[test]
    fn focused_value_orders() {
        assert_eq!(
            order(
                vec![
                    CellValue::Text("10".into()),
                    CellValue::Text("9".into()),
                    CellValue::Text("2".into())
                ],
                Some("BIGINT"),
                Direction::Ascending
            ),
            Some(vec![2, 1, 0])
        );
        assert_eq!(
            order(
                vec![
                    CellValue::Unsigned(u64::MAX),
                    CellValue::Unsigned(i64::MAX as u64)
                ],
                None,
                Direction::Ascending
            ),
            Some(vec![1, 0])
        );
        assert_eq!(
            order(
                vec![
                    CellValue::Text("file10".into()),
                    CellValue::Text("file9".into())
                ],
                None,
                Direction::Ascending
            ),
            Some(vec![1, 0])
        );
    }
    #[test]
    fn truncation_and_shapes_refuse() {
        assert_eq!(
            sorted_row_indexes(
                &rows(vec![CellValue::TruncatedText("x".into())]),
                0,
                None,
                Direction::Ascending
            ),
            None
        );
        assert!(!can_sort_locally(&vec![vec![]], 0));
    }
    #[test]
    fn zero_and_fractional_magnitudes_keep_numeric_order() {
        let values = ["-10", "-0.1", "-0.00001", "0", "0.00001", "0.1", "10"];
        for (i, a) in values.iter().enumerate() {
            for (j, b) in values.iter().enumerate() {
                assert_eq!(decimal_cmp(a, b), Some(i.cmp(&j)), "{a} vs {b}");
            }
        }
        assert_eq!(decimal_cmp("-0", "+0.00"), Some(Ordering::Equal));
    }

    #[test]
    fn extreme_exponents_cannot_overflow_or_panic() {
        assert!(decimal_parts("0.1e-9223372036854775808").is_none());
        assert!(decimal_parts("10e9223372036854775807").is_none());
        assert!(decimal_cmp("1e9223372036854775807", "1").is_none());
    }

    #[test]
    fn ties_are_stable_and_float_nan_is_deterministic() {
        assert_eq!(
            order(
                vec![CellValue::Text("A02".into()), CellValue::Text("a2".into())],
                None,
                Direction::Descending
            ),
            Some(vec![0, 1])
        );
        assert_eq!(
            order(
                vec![
                    CellValue::Float(f64::NAN),
                    CellValue::Float(1.0),
                    CellValue::Float(f64::NEG_INFINITY)
                ],
                None,
                Direction::Ascending
            ),
            Some(vec![2, 1, 0])
        );
        assert_eq!(
            order(
                vec![CellValue::Bytes(vec![2]), CellValue::Bytes(vec![1, 255])],
                None,
                Direction::Ascending
            ),
            Some(vec![1, 0])
        );
    }

    #[test]
    fn exact_decimal_scientific() {
        assert_eq!(decimal_cmp("1e3", "1000.00"), Some(Ordering::Equal));
        assert_eq!(
            decimal_cmp("9007199254740993", "9007199254740992"),
            Some(Ordering::Greater)
        );
    }

    // ---- Regression coverage for the precomputed-key (decorate-sort-undecorate) sort ----

    /// Verbatim copy of the pre-refactor comparator, kept as an oracle so the
    /// Schwartzian transform is proven byte-for-byte compatible on mixed data.
    fn old_natural_cmp(a: &str, b: &str) -> Ordering {
        let x: Vec<char> = a.chars().flat_map(char::to_lowercase).collect();
        let y: Vec<char> = b.chars().flat_map(char::to_lowercase).collect();
        natural_cmp(&x, &y)
    }
    fn old_numeric(v: &CellValue, ty: Option<&str>) -> Option<String> {
        match v {
            CellValue::Signed(x) => Some(x.to_string()),
            CellValue::Unsigned(x) => Some(x.to_string()),
            CellValue::Decimal(s) => Some(s.clone()),
            CellValue::Text(s) if is_numeric_column_type(ty) => Some(s.clone()),
            _ => None,
        }
    }
    fn old_compare(a: &CellValue, b: &CellValue, ty: Option<&str>) -> Ordering {
        if let (CellValue::Boolean(x), CellValue::Boolean(y)) = (a, b) {
            return x.cmp(y);
        }
        if let (Some(x), Some(y)) = (old_numeric(a, ty), old_numeric(b, ty)) {
            return decimal_cmp(&x, &y)
                .unwrap_or_else(|| old_natural_cmp(&display(a), &display(b)));
        }
        match (a, b) {
            (CellValue::Float(x), CellValue::Float(y)) => {
                return match (x.is_nan(), y.is_nan()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    _ => x.partial_cmp(y).unwrap_or(Ordering::Equal),
                };
            }
            (CellValue::Date(x), CellValue::Date(y))
            | (CellValue::DateTime(x), CellValue::DateTime(y))
            | (CellValue::Time(x), CellValue::Time(y)) => return x.cmp(y),
            (CellValue::Bytes(x), CellValue::Bytes(y)) => return x.cmp(y),
            _ => {}
        }
        old_natural_cmp(&display(a), &display(b))
    }
    fn old_sorted_row_indexes(
        rows: &[Vec<CellValue>],
        column: usize,
        ty: Option<&str>,
        direction: Direction,
    ) -> Option<Vec<usize>> {
        if !can_sort_locally(rows, column) {
            return None;
        }
        let mut indexes: Vec<_> = (0..rows.len()).collect();
        indexes.sort_by(|&a, &b| {
            let l = &rows[a][column];
            let r = &rows[b][column];
            match (l, r) {
                (CellValue::Null, CellValue::Null) => a.cmp(&b),
                (CellValue::Null, _) => Ordering::Greater,
                (_, CellValue::Null) => Ordering::Less,
                _ => {
                    let ord = old_compare(l, r, ty);
                    let ord = if direction == Direction::Ascending {
                        ord
                    } else {
                        ord.reverse()
                    };
                    ord.then_with(|| a.cmp(&b))
                }
            }
        });
        Some(indexes)
    }

    fn mixed_200_rows() -> Vec<Vec<CellValue>> {
        let variants = [
            CellValue::Null,
            CellValue::Boolean(true),
            CellValue::Boolean(false),
            CellValue::Signed(-42),
            CellValue::Signed(7),
            CellValue::Unsigned(u64::MAX),
            CellValue::Decimal("-0.00001".into()),
            CellValue::Decimal("10.5".into()),
            CellValue::Text("file10".into()),
            CellValue::Text("file9".into()),
            CellValue::Text("A02".into()),
            CellValue::Text("a2".into()),
            CellValue::Text("-10".into()),
            CellValue::Float(f64::NAN),
            CellValue::Float(1.0),
            CellValue::Float(f64::NEG_INFINITY),
            CellValue::Date("2024-01-02".into()),
            CellValue::DateTime("2024-01-02T03:04:05".into()),
            CellValue::Time("03:04:05".into()),
            CellValue::Bytes(vec![0x00, 0xff]),
        ];
        (0..200)
            .map(|i| vec![variants[i % variants.len()].clone()])
            .collect()
    }

    #[test]
    fn mixed_200_row_page_matches_old_behavior_both_directions() {
        let page = mixed_200_rows();
        for ty in [None, Some("DECIMAL"), Some("BIGINT")] {
            for direction in [Direction::Ascending, Direction::Descending] {
                assert_eq!(
                    sorted_row_indexes(&page, 0, ty, direction),
                    old_sorted_row_indexes(&page, 0, ty, direction),
                    "ty={ty:?} direction={direction:?}"
                );
            }
        }
    }

    #[test]
    fn repeated_sorting_reuses_precomputed_lowercase_keys() {
        LOWERCASE_CALLS.with(|c| c.set(0));
        let page = mixed_200_rows();
        let built = sorted_row_indexes(&page, 0, Some("DECIMAL"), Direction::Ascending);
        assert!(built.is_some());
        assert_eq!(
            LOWERCASE_CALLS.with(|c| c.get()),
            200,
            "one lowercase key per row, none per comparison"
        );

        // Repeated sorts rebuild exactly one key per row each time, never one
        // per comparison, so the O(n log n) work stays allocation-free here.
        for _ in 0..5 {
            let _ = sorted_row_indexes(&page, 0, Some("DECIMAL"), Direction::Descending);
        }
        assert_eq!(
            LOWERCASE_CALLS.with(|c| c.get()),
            200 * 6,
            "lowercase keys built only during decoration"
        );
    }
}
