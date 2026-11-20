//! Host-side timestamp display preparation. Formatting runs on the same
//! worker that decodes a bounded page; system local time is used only when
//! `/etc/localtime` supplies readable TZif rules.

use crate::{settings::TimestampDisplayMode, timestamp_formatter as formatter};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static LOCAL_ZONE: OnceLock<Option<formatter::TimeZoneRules>> = OnceLock::new();

/// Populate from a timestamp worker. UI callers only inspect the cache and
/// never touch the filesystem.
pub fn preload_local_zone() {
    LOCAL_ZONE.get_or_init(system_local_zone);
}

pub fn cached_local_zone() -> Option<&'static formatter::TimeZoneRules> {
    LOCAL_ZONE.get().and_then(Option::as_ref)
}

pub struct TimestampRenderContext {
    mode: TimestampDisplayMode,
    local_zone: Option<formatter::TimeZoneRules>,
    now: i64,
}

impl TimestampRenderContext {
    pub fn new(mode: TimestampDisplayMode, now: i64) -> Self {
        Self {
            mode,
            local_zone: (mode == TimestampDisplayMode::Local)
                .then(|| LOCAL_ZONE.get_or_init(system_local_zone).clone())
                .flatten(),
            now,
        }
    }

    /// Data-type based entry point for callers without a precomputed kind.
    /// Production page preparation passes its per-column kind to `render_kind`;
    /// only the test projection helper still resolves a kind from raw text.
    #[cfg(test)]
    pub fn render(&self, raw: &str, data_type: &str) -> String {
        match formatter::TimestampKind::from_mysql_type(data_type) {
            Some(kind) => self.render_kind(raw, kind),
            None => raw.to_owned(),
        }
    }

    /// Render a value whose column kind was resolved once at page preparation.
    pub fn render_kind(&self, raw: &str, kind: formatter::TimestampKind) -> String {
        render_with_zone(raw, kind, self.mode, self.local_zone.as_ref(), self.now)
    }
}

pub fn display_mode(mode: TimestampDisplayMode) -> formatter::DisplayMode {
    match mode {
        TimestampDisplayMode::Raw => formatter::DisplayMode::Raw,
        TimestampDisplayMode::Local => formatter::DisplayMode::Local,
        TimestampDisplayMode::Utc => formatter::DisplayMode::Utc,
        TimestampDisplayMode::Relative => formatter::DisplayMode::Relative,
    }
}

pub fn system_local_zone() -> Option<formatter::TimeZoneRules> {
    let path = std::path::Path::new("/etc/localtime");
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 1_048_576 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    formatter::TimeZoneRules::from_tzif(&bytes).ok()
}

pub fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs().min(i64::MAX as u64) as i64)
}

#[cfg(test)]
pub fn render(raw: &str, data_type: &str, mode: TimestampDisplayMode, now: i64) -> String {
    TimestampRenderContext::new(mode, now).render(raw, data_type)
}

pub fn render_with_zone(
    raw: &str,
    kind: formatter::TimestampKind,
    mode: TimestampDisplayMode,
    local_zone: Option<&formatter::TimeZoneRules>,
    now: i64,
) -> String {
    formatter::render(
        raw,
        kind,
        formatter::Interpretation::default(),
        display_mode(mode),
        local_zone,
        now,
    )
}

/// Format a retained bounded page using the effective mode for each column.
/// The input snapshot contains raw values, so changing presentation never
/// changes clipboard, edit, or export data.
pub fn format_grid_snapshot_with_column_modes(
    snapshot: &crate::grid::TimestampSourceSnapshot,
    modes: &[TimestampDisplayMode],
    now: i64,
) -> Vec<Vec<String>> {
    let kinds = snapshot
        .data_types
        .iter()
        .map(|data_type| formatter::TimestampKind::from_mysql_type(data_type))
        .collect::<Vec<_>>();
    let contexts = snapshot
        .data_types
        .iter()
        .enumerate()
        .map(|(column, _)| {
            TimestampRenderContext::new(
                modes
                    .get(column)
                    .copied()
                    .unwrap_or(TimestampDisplayMode::Raw),
                now,
            )
        })
        .collect::<Vec<_>>();
    snapshot
        .rows
        .iter()
        .enumerate()
        .map(|(row_index, row)| {
            row.iter()
                .enumerate()
                .map(|(column, raw)| match raw {
                    None if kinds.get(column).is_some_and(Option::is_some) => "—".to_owned(),
                    None => "NULL".to_owned(),
                    Some(raw) => {
                        let rendered = kinds
                            .get(column)
                            .copied()
                            .flatten()
                            .zip(contexts.get(column))
                            .map_or_else(
                                || raw.clone(),
                                |(kind, context)| context.render_kind(raw, kind),
                            );
                        if snapshot
                            .truncated
                            .get(row_index)
                            .and_then(|row| row.get(column))
                            .copied()
                            .unwrap_or(false)
                        {
                            format!("{rendered} …")
                        } else {
                            rendered
                        }
                    }
                })
                .collect()
        })
        .collect()
}

pub fn is_timestamp_type(data_type: &str) -> bool {
    formatter::TimestampKind::from_mysql_type(data_type).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_render_utc_and_local_without_assuming_a_zone() {
        let raw = "2024-01-02 03:04:05";
        assert_eq!(render(raw, "datetime", TimestampDisplayMode::Raw, 0), raw);
        assert_eq!(
            render(raw, "datetime", TimestampDisplayMode::Utc, 0),
            "2024-01-02T03:04:05Z"
        );
        // If no explicit system zone is available, Local safely remains raw.
        if system_local_zone().is_none() {
            assert_eq!(render(raw, "datetime", TimestampDisplayMode::Local, 0), raw);
        }
    }

    #[test]
    fn relative_mode_uses_an_explicit_fake_clock() {
        let raw = "2024-01-02 03:04:05";
        assert_eq!(
            render(
                raw,
                "timestamp",
                TimestampDisplayMode::Relative,
                1_704_164_645
            ),
            "in 0 sec."
        );
    }

    #[test]
    fn new_and_retained_page_projections_apply_overrides_without_changing_raw_source() {
        let source = crate::grid::TimestampSourceSnapshot {
            table_key: "profile:tenant:events".into(),
            data_types: vec!["datetime".into(), "datetime".into()],
            rows: vec![vec![
                Some("2024-01-02 03:04:05".into()),
                Some("2024-01-02 03:04:05".into()),
            ]],
            truncated: vec![vec![false, false]],
        };
        let first = format_grid_snapshot_with_column_modes(
            &source,
            &[TimestampDisplayMode::Raw, TimestampDisplayMode::Relative],
            1_704_164_645,
        );
        assert_eq!(first[0][0], "2024-01-02 03:04:05");
        assert_eq!(first[0][1], "in 0 sec.");

        // A retained page is rebuilt from the same immutable raw values after
        // the global default changes; the column override still wins.
        let retained = format_grid_snapshot_with_column_modes(
            &source,
            &[TimestampDisplayMode::Raw, TimestampDisplayMode::Utc],
            1_704_164_645,
        );
        assert_eq!(retained[0][0], "2024-01-02 03:04:05");
        assert_eq!(retained[0][1], "2024-01-02T03:04:05Z");
        assert_eq!(source.rows[0][0].as_deref(), Some("2024-01-02 03:04:05"));
    }

    #[test]
    fn null_timestamp_cells_render_em_dash_while_other_columns_stay_null() {
        let source = crate::grid::TimestampSourceSnapshot {
            table_key: "profile:tenant:events".into(),
            data_types: vec!["datetime".into(), "int".into()],
            rows: vec![vec![None, None]],
            truncated: vec![vec![false, false]],
        };
        let projected = format_grid_snapshot_with_column_modes(
            &source,
            &[TimestampDisplayMode::Raw, TimestampDisplayMode::Raw],
            0,
        );
        assert_eq!(projected[0][0], "—");
        assert_eq!(projected[0][1], "NULL");
    }
}
