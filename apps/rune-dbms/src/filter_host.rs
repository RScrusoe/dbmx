//! State adapter between the reusable filter editor and the browse worker.
use crate::{filter_editor::FilterEditorEffect, filter_editor_view::FilterEditorHost, State};
use crate::{timestamp_formatter as formatter, timestamp_host};
use my_dbms_ffi::TableColumnRecord;
use std::rc::Rc;

/// Shared confirmation for applying filters from the editor or the cell menu.
pub(crate) const FILTER_APPLIED_STATUS: &str = "Filters applied";

/// Datetime filter input is always canonicalized for the executed predicate;
/// display mode only affects how stored values are rendered.
fn canonicalize_with_zone(
    value: &str,
    kind: formatter::TimestampKind,
    zone: Option<&formatter::TimeZoneRules>,
) -> String {
    // Date-only predicates have no wall-clock component to reinterpret.
    if value.len() == 10
        && value.as_bytes().get(4) == Some(&b'-')
        && value.as_bytes().get(7) == Some(&b'-')
    {
        return value.to_owned();
    }
    formatter::canonical_filter_value(value, kind, zone)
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
    canonicalize_with_zone(value, kind, zone)
}

impl FilterEditorHost for State {
    fn filter_editor(&self) -> &crate::filter_editor::FilterEditorModel {
        &self.filter_editor
    }

    fn filter_editor_mut(&mut self) -> &mut crate::filter_editor::FilterEditorModel {
        &mut self.filter_editor
    }

    fn filter_columns(&self) -> Rc<[TableColumnRecord]> {
        self.grid.column_metadata_shared()
    }

    fn filter_conversion_revision(&self) -> u64 {
        // Canonicalization reads the installed table identity and timestamp
        // preferences; either changing can change the prepared draft.
        self.page_generation
            .wrapping_mul(31)
            .wrapping_add(self.timestamp_generation)
    }

    fn filter_editor_expanded(&self) -> bool {
        self.filter_editor_expanded
    }

    fn set_filter_editor_expanded(&mut self, expanded: bool) {
        self.filter_editor_expanded = expanded;
    }

    fn has_applied_filters(&self) -> bool {
        !self.browse.filters.is_empty()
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
        let metadata = self.grid.column_metadata_shared();
        let column = metadata.iter().find(|item| item.name == column)?;
        if !timestamp_host::is_timestamp_type(&column.data_type) {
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
        let applied = match effect {
            FilterEditorEffect::Apply(filters) => {
                self.browse.filters = filters;
                true
            }
            FilterEditorEffect::Clear => {
                self.browse.filters.clear();
                false
            }
            FilterEditorEffect::Refresh => {
                self.browse.filter_draft = self.filter_editor.draft_rows();
                if self.table.is_some() {
                    crate::request_filter_page(self);
                }
                return;
            }
        };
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
        // Filters are part of the table's durable snapshot: reopening the same
        // database/table starts with them applied.
        crate::persist_browse_preference(self);
        if self.table.is_some() {
            crate::request_filter_page(self);
        }
        if applied {
            // Set after the page request so the confirmation is not overwritten
            // by the request's own "Engine unavailable" status.
            self.status = FILTER_APPLIED_STATUS.into();
            self.error = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::TimestampDisplayMode;

    fn zone() -> formatter::TimeZoneRules {
        formatter::TimeZoneRules::from_tzif(
            &std::fs::read("/usr/share/zoneinfo/America/New_York").unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn apply_canonicalizes_both_between_values() {
        let ny = zone();
        for (endpoint, expected) in [
            ("2026-08-21 10:30:00", "2026-08-21 14:30:00"),
            ("2026-08-21 11:45:00", "2026-08-21 15:45:00"),
        ] {
            assert_eq!(
                canonicalize_with_zone(endpoint, formatter::TimestampKind::DateTime, Some(&ny)),
                expected
            );
        }
    }

    #[test]
    fn apply_preserves_dates_offsets_invalid_values_and_missing_zone() {
        let ny = zone();
        for input in ["2026-08-21", "2026-08-21T10:30:00-04:00", "not a date"] {
            assert_eq!(
                canonicalize_with_zone(input, formatter::TimestampKind::DateTime, Some(&ny)),
                input
            );
        }
        assert_eq!(
            canonicalize_with_zone(
                "2026-08-21 10:30:00",
                formatter::TimestampKind::DateTime,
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
        assert_eq!(
            state.settings.settings.default_timestamp_mode,
            TimestampDisplayMode::Relative
        );
        assert_eq!(
            convert_current_value(&state, &column, input, Some(&ny)),
            canonical,
            "the default Relative mode still canonicalizes datetime predicates"
        );
        let identity = crate::timestamp_identity(&state).unwrap();
        let key = crate::timestamp_controls_host::key(&identity, &column);
        for mode in [
            TimestampDisplayMode::Raw,
            TimestampDisplayMode::Local,
            TimestampDisplayMode::Utc,
        ] {
            state.timestamp_overrides.insert(key.clone(), mode);
            assert_eq!(
                convert_current_value(&state, &column, input, Some(&ny)),
                canonical,
                "mode {mode:?} still canonicalizes datetime predicates"
            );
        }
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
    fn host_conversion_leaves_text_and_json_filter_values_untouched() {
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        let columns = state.grid.column_metadata();
        let typed = "  key: \"value\"  ";
        for (column, operator) in [
            ("payload", crate::filter_editor::FilterOperator::Contains),
            ("event", crate::filter_editor::FilterOperator::StartsWith),
        ] {
            let mut model = crate::filter_editor::FilterEditorModel::default();
            model.rows.push(crate::filter_editor::FilterRow::new(
                column.into(),
                operator,
                true,
                typed.into(),
                String::new(),
            ));
            let filters = model
                .prepare(&columns, |column, value| {
                    state.convert_filter_value(column, value)
                })
                .unwrap();
            assert_eq!(
                filters[0].value.as_deref(),
                Some(typed),
                "{operator:?} on {column} binds the exact typed bytes"
            );
        }
    }

    #[test]
    fn invalid_filter_draft_reports_validation_but_still_requests_a_page() {
        let mut state = crate::State::default();
        crate::fixture_grid_scene(&mut state);
        let artifact_dir = std::env::temp_dir().join(format!(
            "mydbms-rune-filter-host-invalid-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&artifact_dir);
        std::fs::create_dir_all(&artifact_dir).unwrap();
        state.engine = Some(
            my_dbms_ffi::ExplorerEngine::open(
                artifact_dir
                    .join("state.sqlite")
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated test engine"),
        );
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
        let before_generation = runtime.state.page_generation;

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
        assert!(
            runtime.state.page_generation > before_generation,
            "an invalid draft still requests a refresh"
        );

        // Positive control: a valid draft promotes and fetches too.
        runtime.state.error = Some("stale filter error".into());
        runtime.state.filter_editor.rows[0].value = "5".into();
        click_apply(&mut runtime);
        assert_eq!(
            runtime.state.browse.filters.len(),
            1,
            "a valid draft applies"
        );
        assert_eq!(
            runtime.state.status, FILTER_APPLIED_STATUS,
            "filter apply reports the shared confirmation"
        );
        assert!(
            runtime.state.error.is_none(),
            "a valid apply clears a stale error"
        );
    }
}
