//! State adapter between the reusable filter editor and the browse worker.
use crate::{filter_editor::FilterEditorEffect, filter_editor_view::FilterEditorHost, State};
use crate::{settings::TimestampDisplayMode, timestamp_formatter as formatter, timestamp_host};
use my_dbms_ffi::TableColumnRecord;

fn canonicalize_with_zone(
    value: &str,
    kind: formatter::TimestampKind,
    mode: TimestampDisplayMode,
    zone: Option<&formatter::TimeZoneRules>,
) -> String {
    if mode == TimestampDisplayMode::Local {
        // Date-only predicates have no wall-clock component to reinterpret.
        if value.len() == 10
            && value.as_bytes().get(4) == Some(&b'-')
            && value.as_bytes().get(7) == Some(&b'-')
        {
            return value.to_owned();
        }
        formatter::canonical_filter_value(value, kind, zone)
    } else {
        value.to_owned()
    }
}

fn convert_current_value(
    state: &State,
    column: &str,
    value: &str,
    zone: Option<&formatter::TimeZoneRules>,
) -> String {
    let Some(identity) = crate::timestamp_identity(state) else {
        return value.to_owned();
    };
    // Navigation may retain the preceding page while its replacement loads.
    // Its column metadata must never reinterpret the destination's filters.
    if state.grid.table_key()
        != crate::grid_table_key(&identity.profile_id, &identity.database, &identity.table)
    {
        return value.to_owned();
    }
    let columns = state.grid.column_metadata();
    let Some(metadata) = columns.iter().find(|item| item.name == column) else {
        return value.to_owned();
    };
    let Some(kind) = formatter::TimestampKind::from_mysql_type(&metadata.data_type) else {
        return value.to_owned();
    };
    let mode = state
        .timestamp_overrides
        .get(&crate::timestamp_controls_host::key(&identity, column))
        .copied()
        .unwrap_or(state.settings.settings.default_timestamp_mode);
    canonicalize_with_zone(value, kind, mode, zone)
}

impl FilterEditorHost for State {
    fn filter_editor(&self) -> &crate::filter_editor::FilterEditorModel {
        &self.filter_editor
    }

    fn filter_editor_mut(&mut self) -> &mut crate::filter_editor::FilterEditorModel {
        &mut self.filter_editor
    }

    fn filter_columns(&self) -> Vec<TableColumnRecord> {
        self.grid.column_metadata()
    }

    fn convert_filter_value(&self, column: &str, value: &str) -> String {
        convert_current_value(self, column, value, timestamp_host::cached_local_zone())
    }

    fn filter_value_hint(&self, column: &str) -> Option<String> {
        let identity = crate::timestamp_identity(self)?;
        // Navigation may retain the preceding page while its replacement loads.
        // Its column metadata must never describe the destination's filters.
        if self.grid.table_key()
            != crate::grid_table_key(&identity.profile_id, &identity.database, &identity.table)
        {
            return None;
        }
        let metadata = self
            .grid
            .column_metadata()
            .into_iter()
            .find(|item| item.name == column)?;
        if !timestamp_host::is_timestamp_type(&metadata.data_type) {
            return None;
        }
        Some("Entered in local time · applied as UTC".to_owned())
    }

    fn filter_value_changed(&mut self, value: &str) {
        self.filter_value.replace_text(value.to_owned());
    }

    fn filter_column_changed(&mut self, value: &str) {
        self.filter_column = Some(value.to_owned());
        self.filter_column_select_open = false;
    }

    fn filter_column_select_open_changed(&mut self, open: bool) {
        self.filter_column_select_open = open;
    }

    fn filter_editor_effect(&mut self, effect: FilterEditorEffect) {
        match effect {
            FilterEditorEffect::Apply(filters) => self.browse.filters = filters,
            FilterEditorEffect::Clear => self.browse.filters.clear(),
        }
        self.browse.filter_draft = self.filter_editor.draft_rows();
        self.browse.offset = 0;
        self.filter_value.replace_text(
            self.browse
                .filters
                .first()
                .and_then(|filter| filter.value.clone())
                .unwrap_or_default(),
        );
        self.filter_column = self
            .browse
            .filters
            .first()
            .map(|filter| filter.column.clone());
        if self.table.is_some() {
            crate::request_table_page(self, true, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> formatter::TimeZoneRules {
        formatter::TimeZoneRules::from_tzif(
            &std::fs::read("/usr/share/zoneinfo/America/New_York").unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn apply_canonicalizes_both_between_values_only_in_local_mode() {
        let ny = zone();
        for (endpoint, expected) in [
            ("2026-08-21 10:30:00", "2026-08-21 14:30:00"),
            ("2026-08-21 11:45:00", "2026-08-21 15:45:00"),
        ] {
            assert_eq!(
                canonicalize_with_zone(
                    endpoint,
                    formatter::TimestampKind::DateTime,
                    TimestampDisplayMode::Local,
                    Some(&ny)
                ),
                expected
            );
            for mode in [
                TimestampDisplayMode::Raw,
                TimestampDisplayMode::Utc,
                TimestampDisplayMode::Relative,
            ] {
                assert_eq!(
                    canonicalize_with_zone(
                        endpoint,
                        formatter::TimestampKind::DateTime,
                        mode,
                        Some(&ny)
                    ),
                    endpoint
                );
            }
        }
    }

    #[test]
    fn apply_preserves_dates_offsets_invalid_values_and_missing_zone() {
        let ny = zone();
        for input in ["2026-08-21", "2026-08-21T10:30:00-04:00", "not a date"] {
            assert_eq!(
                canonicalize_with_zone(
                    input,
                    formatter::TimestampKind::DateTime,
                    TimestampDisplayMode::Local,
                    Some(&ny)
                ),
                input
            );
        }
        assert_eq!(
            canonicalize_with_zone(
                "2026-08-21 10:30:00",
                formatter::TimestampKind::DateTime,
                TimestampDisplayMode::Local,
                None
            ),
            "2026-08-21 10:30:00"
        );
    }
    #[test]
    fn mounted_filter_modes_overrides_and_stale_metadata() {
        let ny = zone();
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        let column = state
            .grid
            .column_metadata()
            .into_iter()
            .find(|c| formatter::TimestampKind::from_mysql_type(&c.data_type).is_some())
            .unwrap()
            .name;
        let input = "2026-08-21 10:30:00";
        let canonical = "2026-08-21 14:30:00";
        state.settings.settings.default_timestamp_mode = TimestampDisplayMode::Local;
        assert_eq!(
            convert_current_value(&state, &column, input, Some(&ny)),
            canonical
        );
        let identity = crate::timestamp_identity(&state).unwrap();
        let key = crate::timestamp_controls_host::key(&identity, &column);
        state
            .timestamp_overrides
            .insert(key.clone(), TimestampDisplayMode::Raw);
        assert_eq!(
            convert_current_value(&state, &column, input, Some(&ny)),
            input
        );
        state.settings.settings.default_timestamp_mode = TimestampDisplayMode::Utc;
        state
            .timestamp_overrides
            .insert(key, TimestampDisplayMode::Local);
        assert_eq!(
            convert_current_value(&state, &column, input, Some(&ny)),
            canonical
        );
        state.database = Some("different_database".into());
        assert_eq!(
            convert_current_value(&state, &column, input, Some(&ny)),
            input
        );
    }

    #[test]
    fn filter_value_hint_only_for_datetime_columns() {
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        let hint = "Entered in local time · applied as UTC";

        assert_eq!(
            state.filter_value_hint("created_at").as_deref(),
            Some(hint),
            "datetime column shows the local-time/UTC note"
        );
        for column in ["id", "event", "state", "payload"] {
            assert_eq!(
                state.filter_value_hint(column).as_deref(),
                None,
                "non-datetime column {column} has no note"
            );
        }
        state.database = Some("different_database".into());
        assert_eq!(
            state.filter_value_hint("created_at").as_deref(),
            None,
            "stale metadata does not describe the filter target"
        );
    }

    #[test]
    fn model_prepare_converts_both_between_drafts_without_changing_them() {
        let ny = zone();
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        state.settings.settings.default_timestamp_mode = TimestampDisplayMode::Local;
        let columns = state.grid.column_metadata();
        let column = columns
            .iter()
            .find(|c| formatter::TimestampKind::from_mysql_type(&c.data_type).is_some())
            .unwrap()
            .name
            .clone();
        state.filter_editor.rows = vec![crate::filter_editor::FilterRow::new(
            column,
            crate::filter_editor::FilterOperator::Between,
            true,
            "2026-08-21 10:30:00".into(),
            "2026-08-21 11:45:00".into(),
        )];
        let drafts = state.filter_editor.draft_rows();
        let filters = state
            .filter_editor
            .prepare(&columns, |column, value| {
                convert_current_value(&state, column, value, Some(&ny))
            })
            .unwrap();
        assert_eq!(filters[0].value.as_deref(), Some("2026-08-21 14:30:00"));
        assert_eq!(
            filters[0].second_value.as_deref(),
            Some("2026-08-21 15:45:00")
        );
        assert_eq!(state.filter_editor.draft_rows(), drafts);
    }

    #[test]
    fn invalid_filter_draft_does_not_apply_or_request_page() {
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        state.filter_editor.rows = vec![crate::filter_editor::FilterRow::new(
            "id".into(),
            crate::filter_editor::FilterOperator::Equal,
            true,
            String::new(),
            String::new(),
        )];
        let mut runtime = rune::Runtime::new(
            state,
            crate::view,
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);

        let before_filters = runtime.state.browse.filters.clone();
        let before_status = runtime.state.status.clone();

        let click_apply = |rt: &mut rune::Runtime<crate::State>| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("filter-editor-apply"))
                .expect("rendered Apply button")
                .rect;
            let p = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            rt.pointer_down(p.0, p.1);
            rt.pointer_up(p.0, p.1);
            rt.frame(0.0);
        };

        click_apply(&mut runtime);
        assert!(
            runtime.state.filter_editor.validation.is_some(),
            "an invalid draft shows validation feedback"
        );
        assert_eq!(
            runtime.state.browse.filters, before_filters,
            "an invalid draft is not applied"
        );
        assert_eq!(
            runtime.state.status, before_status,
            "an invalid draft dispatches zero page requests"
        );

        // Positive control: a valid draft applies and does request a page,
        // proving the unchanged status above reflects a suppressed request.
        runtime.state.filter_editor.rows[0].value = "5".into();
        click_apply(&mut runtime);
        assert_eq!(
            runtime.state.browse.filters.len(),
            1,
            "a valid draft applies"
        );
        assert_eq!(
            runtime.state.status, "Engine unavailable",
            "a valid draft reaches request_table_page with no engine attached"
        );
    }
}
