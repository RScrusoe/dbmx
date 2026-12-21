use super::*;

fn page() -> TablePageRecord {
    TablePageRecord {
        columns: Some(vec![TableColumnRecord {
            name: "id".into(),
            data_type: "BIGINT".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: false,
        }]),
        column_chunks: vec![ColumnChunk {
            kind: ColumnKind::SignedInteger,
            null_bitmap: vec![],
            int64_values: vec![7],
            float64_values: vec![],
            string_values: vec![],
            binary_values: vec![],
            truncated_bitmap: vec![],
        }],
        offset: 0,
        page_size: 50,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 1,
        column_count: 1,
        schema_generation: 1,
        effective_sort: None,
    }
}

fn completion(s: &State, generation: u64) -> PageCompletion {
    let profile = s.profile.clone().unwrap();
    let database = s.database.clone().unwrap();
    let table = s.table.clone().unwrap();
    let key = grid_table_key(&profile, &database, &table);
    let prepared = grid::prepare_page(key.clone(), &page(), None).unwrap();
    let app = App::new(AppSpec::new(
        "cache test",
        (100.0, 100.0),
        State::default,
        view,
    ));
    PageCompletion {
        presentation_key: tabs_host::contextual_ui_key(s, &profile, &database, &table),
        tab_id: tabs_host::active_tab_id(s),
        session_id: tabs_host::active_session_id(s),
        displayed_request: TableBrowseInput {
            offset: s.browse.offset,
            page_size: s.browse.page_size,
            filters: s.browse.filters.clone(),
            sort: s.browse.sort.clone(),
            default_sort: None,
        },
        profile,
        database,
        table,
        generation,
        key,
        result: Ok((prepared, true, false, 1, 0, None, None)),
        timestamp_handle: app.handle(),
        refresh_status: None,
    }
}

#[test]
fn restored_tab_installs_saved_presentation_only_for_current_completion() {
    let mut state = State::default();
    state.profile = Some("profile".into());
    state.database = Some("tenant".into());
    state.table = Some("events".into());
    tabs_host::initialize(&mut state, None);
    tabs_host::navigation_changed(&mut state);
    let first = completion(&state, state.page_generation);
    complete_table_page(&mut state, first);
    let id = state.grid.column_identity_at(0).unwrap().to_owned();
    let row = state.grid.row_identity_at(0).unwrap().to_owned();
    state.grid.table_state_mut().set_column_width(id, 240.0);
    state.grid.table_state_mut().select(row.clone());
    state.browse.page_size = BrowsePageSize::Fifty;
    state.browse.filters = vec![TableFilterInput {
        column: "id".into(),
        operator: TableFilterOperator::Equal,
        value: Some("7".into()),
        second_value: None,
    }];
    state
        .filter_editor
        .install_applied(&state.grid.column_metadata(), &state.browse.filters);
    let original_tab = tabs_host::active_tab_id(&state);
    tabs_host::add(&mut state);
    tabs_host::select(&mut state, &original_tab, &mut Tx::default());
    assert_eq!(state.browse.page_size, BrowsePageSize::Fifty);
    assert_eq!(state.browse.filters[0].value.as_deref(), Some("7"));
    assert!(!state.has_page);
    let mut runtime = rune::Runtime::new(state, view, (900.0, 620.0), rune::Env::new(true, 1.0));
    runtime.frame(0.0);
    for case in 0..4 {
        let mut stale = completion(&runtime.state, runtime.state.page_generation);
        match case {
            0 => stale.generation = stale.generation.wrapping_sub(1),
            1 => stale.tab_id = "other-tab".into(),
            2 => stale.session_id = "other-session".into(),
            _ => stale.table = "other-table".into(),
        }
        complete_table_page(&mut runtime.state, stale);
        assert!(!runtime.state.has_page);
        assert_eq!(runtime.state.grid.row_count(), 0);
        assert_eq!(runtime.state.browse.page_size, BrowsePageSize::Fifty);
        assert_eq!(runtime.state.browse.filters[0].value.as_deref(), Some("7"));
    }
    let accepted = completion(&runtime.state, runtime.state.page_generation);
    complete_table_page(&mut runtime.state, accepted);
    assert!(runtime.state.has_page);
    assert_eq!(runtime.state.filter_editor.applied.len(), 1);
    assert_eq!(
        runtime.state.filter_editor.applied[0].value.as_deref(),
        Some("7")
    );
    assert_eq!(runtime.state.filter_editor.rows[0].displayed_value(), "7");
    assert_eq!(
        runtime
            .state
            .grid
            .table_state()
            .column_width(runtime.state.grid.column_identity_at(0).unwrap()),
        Some(240.0)
    );
    assert_eq!(
        runtime.state.grid.table_state().cursor(),
        Some(row.as_str())
    );
    assert_eq!(runtime.state.browse.page_size, BrowsePageSize::Fifty);
    assert_eq!(runtime.state.browse.filters[0].value.as_deref(), Some("7"));
    runtime.frame(1.0 / 60.0);
    assert!(runtime
        .elements()
        .iter()
        .any(|element| element.key.as_deref() == Some("context-tab-rune-tab-1")));
}
