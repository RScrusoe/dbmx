//! Read-only presentation of the explicit schema diagnostics scan.
//!
//! Findings are grouped by severity and every suggested fix is copy-only text:
//! this view has no execution path and no durable state.

use crate::ai_context::{build_prompt, PromptContext};
use crate::overview::schema_diagnostics::{
    scan_unavailable_message, suggestion_text, ScanState, TriggerState,
};
use crate::*;
use my_dbms_ffi::{SchemaFindingRecord, SchemaFindingSeverity};
use rune::{col, el, row, text, El, ScrollSpec, TextStyle};
use rune_kit::{Button, ButtonVariant};

const VIEW_TITLE: &str = "Schema diagnostics";
const VIEW_SUBTITLE: &str = "Read-only metadata check of the current database";
const IDLE_TEXT: &str = "No scan yet. Use Scan schema to check this database.";
const COPY_LABEL: &str = "Copy suggested SQL";

/// Renders the last explicit scan snapshot, or its idle/loading/error state.
pub(crate) fn view(scan: &ScanState, k: &rune_kit::Kit) -> El {
    let mut body = col()
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(8.0)
        .fill(k.c.layer_02);
    body = body.child(
        col()
            .w_full()
            .gap(3.0)
            .child(
                text(VIEW_TITLE)
                    .font(TextStyle::new(17.0, 650.0))
                    .color(k.c.text_base),
            )
            .child(
                text(VIEW_SUBTITLE)
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap_anywhere(),
            ),
    );
    if scan.loading {
        return body.child(
            text("Scanning schema metadata…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    if scan.unavailable {
        return body
            .child(
                text(scan_unavailable_message())
                    .font(k.ty.small)
                    .color(k.c.warning.fg)
                    .w_full()
                    .wrap_anywhere()
                    .key("schema-scan-unavailable-banner"),
            )
            .child(
                text("Use Scan schema again after the connection is ready.")
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap_anywhere(),
            );
    }
    if let Some(error) = &scan.error {
        return body.child(
            text(error)
                .color(k.c.danger.fg)
                .wrap_anywhere()
                .key("schema-scan-error-banner"),
        );
    }
    let Some(data) = &scan.data else {
        return body.child(text(IDLE_TEXT).font(k.ty.small).color(k.c.text_muted));
    };
    if data.findings.is_empty() {
        body = body.child(
            text(format!("No findings in {} tables.", data.tables_examined))
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    for (heading, severity) in [
        ("Warnings", SchemaFindingSeverity::Warning),
        ("Notices", SchemaFindingSeverity::Notice),
    ] {
        let group: Vec<&SchemaFindingRecord> = data
            .findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .collect();
        if group.is_empty() {
            continue;
        }
        body = body.child(
            text(format!("{heading} · {}", group.len()))
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        );
        for (index, finding) in group.iter().enumerate() {
            let mut card = col()
                .w_full()
                .gap(6.0)
                .padding(10.0)
                .radius(6.0)
                .fill(k.c.layer_01)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            text(&finding.object_name)
                                .font(TextStyle::new(14.0, 600.0))
                                .color(k.c.text_base)
                                .wrap_anywhere(),
                        )
                        .child(
                            text(&finding.check_id)
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .wrap_anywhere(),
                        ),
                )
                .child(
                    text(&finding.explanation)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap_anywhere(),
                );
            if let Some(sql) = suggestion_text(finding).map(str::to_owned) {
                let copy_sql = sql.clone();
                card = card
                    .child(
                        text(sql)
                            .font(k.ty.mono)
                            .color(k.c.text_base)
                            .w_full()
                            .wrap_anywhere(),
                    )
                    .child(
                        Button::new(COPY_LABEL)
                            .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                                tx.copy(copy_sql.clone());
                            })
                            .build(k)
                            .key(format!("schema-scan-copy-{index}")),
                    );
            }
            let prompt = finding_ai_prompt(
                finding,
                scan.identity
                    .as_ref()
                    .map(|(_, database)| database.as_str()),
                data.tables_examined,
                data.rows_examined,
            );
            card = card.child(
                Button::new("Copy prompt for AI")
                    .variant(ButtonVariant::Ghost)
                    .help("Copy a focused explanation prompt for this finding")
                    .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                        tx.copy(prompt.clone());
                    })
                    .build(k)
                    .key(format!("schema-scan-ai-{index}")),
            );
            body = body.child(card);
        }
    }
    if data.truncated {
        body = body.child(
            text("Some findings were omitted; the scan is deliberately bounded.")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        );
    }
    body
}

/// Builds a bounded, secret-free prompt for one schema finding. The suggested
/// DDL already shown on screen is the only `raw` text supplied.
fn finding_ai_prompt(
    finding: &SchemaFindingRecord,
    database: Option<&str>,
    tables_examined: u32,
    rows_examined: u32,
) -> String {
    let mut details: Vec<(&str, String)> = Vec::new();
    details.push(("Table", finding.object_name.clone()));
    if let Some(database) = database {
        details.push(("Database", database.to_owned()));
    }
    details.push(("Finding", finding.check_id.clone()));
    details.push(("Description", finding.explanation.clone()));
    details.push(("Tables examined", tables_examined.to_string()));
    details.push(("Rows examined", rows_examined.to_string()));
    let ctx = PromptContext {
        title: "Understand this schema finding",
        sql: None,
        mode: None,
        details,
        raw: suggestion_text(finding),
        ask:
            "Explain this schema finding in beginner terms, why it matters, and 2-3 concrete fixes.",
    };
    build_prompt(&ctx)
}

/// Bounded, secret-free prompt for a database object's source. Redaction is
/// applied by `build_prompt` to both the metadata and the raw definition.
fn object_ai_prompt(
    kind: &str,
    qualified_name: &str,
    extra_details: Vec<(&str, String)>,
    source: &str,
) -> String {
    let mut details = vec![
        ("Kind", kind.to_owned()),
        ("Object", qualified_name.to_owned()),
    ];
    details.extend(extra_details);
    let ctx = PromptContext {
        title: "Understand this database object",
        sql: None,
        mode: None,
        details,
        raw: Some(source),
        ask: "Explain what this object does in plain English, when it runs, and any side effects.",
    };
    build_prompt(&ctx)
}

// -- F4 phase 1: read-only trigger source viewer -----------------------------

/// Renders the last explicit trigger read. When no read has been requested the
/// element is zero-height, so captures without triggers stay unchanged and no
/// sidebar or overview geometry is altered.
pub(crate) fn triggers_view(state: &TriggerState, k: &rune_kit::Kit) -> El {
    if state.identity.is_none() && state.data.is_none() && !state.loading && state.error.is_none() {
        return el().key("triggers-empty").h(0.0);
    }
    let mut body = col()
        .key("triggers-view")
        .w_full()
        .gap(8.0)
        .padding(14.0)
        .radius(8.0)
        .fill(k.c.layer_02);
    let table = state
        .identity
        .as_ref()
        .map_or("this table", |(_, _, table)| table.as_str());
    body = body.child(
        col()
            .w_full()
            .gap(3.0)
            .child(
                text(format!("Triggers · {table}"))
                    .font(TextStyle::new(17.0, 650.0))
                    .color(k.c.text_base),
            )
            .child(
                text("Read-only · fetched on demand · never executed")
                    .font(k.ty.small)
                    .color(k.c.text_muted),
            ),
    );
    if state.loading {
        return body.child(
            text("Reading trigger metadata…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    if state.unavailable {
        return body.child(
            text("Triggers are unavailable — reconnect, then use View triggers again.")
                .font(k.ty.small)
                .color(k.c.warning.fg)
                .w_full()
                .wrap_anywhere()
                .key("triggers-unavailable-banner"),
        );
    }
    if let Some(error) = &state.error {
        return body.child(
            text(error)
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .w_full()
                .wrap_anywhere()
                .key("triggers-error-banner"),
        );
    }
    let Some(data) = &state.data else {
        return body.child(
            text("No trigger metadata was read.")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    };
    if data.is_empty() {
        return body.child(
            text("No triggers are defined for this table.")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .key("triggers-none"),
        );
    }
    body = body.child(
        text(format!("{} triggers", data.len()))
            .font(k.ty.ui_medium)
            .color(k.c.text_base),
    );
    let mut list = col()
        .w_full()
        .min_h(0.0)
        .max_h(320.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for trigger in data {
        let mut card = col()
            .w_full()
            .gap(6.0)
            .padding(10.0)
            .radius(6.0)
            .fill(k.c.layer_01)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        text(&trigger.name)
                            .font(TextStyle::new(13.0, 600.0))
                            .color(k.c.text_base)
                            .wrap_anywhere(),
                    )
                    .child(
                        text(format!(
                            "{} {} · {}",
                            trigger.timing, trigger.event, trigger.orientation
                        ))
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap_anywhere(),
                    ),
            )
            .child(
                text(&trigger.source)
                    .font(k.ty.mono)
                    .color(k.c.text_base)
                    .w_full()
                    .wrap_anywhere()
                    .key(format!("trigger-source-{}", trigger.name)),
            );
        if trigger.source_truncated {
            card = card.child(
                text("Source was truncated by the bounded read.")
                    .font(k.ty.small)
                    .color(k.c.warning.fg),
            );
        }
        let copy_source = trigger.source.clone();
        card = card.child(
            Button::new("Copy source")
                .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                    tx.copy(copy_source.clone());
                })
                .build(k)
                .key(format!("trigger-copy-{}", trigger.name)),
        );
        let qualified_name = state
            .identity
            .as_ref()
            .map(|(_, database, _)| format!("`{database}`.`{}`", trigger.name))
            .unwrap_or_else(|| trigger.name.clone());
        let mut extra = Vec::<(&str, String)>::new();
        if !trigger.timing.is_empty() {
            extra.push(("Timing", trigger.timing.clone()));
        }
        if !trigger.event.is_empty() {
            extra.push(("Event", trigger.event.clone()));
        }
        if !trigger.orientation.is_empty() {
            extra.push(("Orientation", trigger.orientation.clone()));
        }
        let prompt = object_ai_prompt("TRIGGER", &qualified_name, extra, &trigger.source);
        card = card.child(
            Button::new("Copy prompt for AI")
                .variant(ButtonVariant::Ghost)
                .help("Copy a focused explanation prompt for this trigger")
                .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                    tx.copy(prompt.clone());
                })
                .build(k)
                .key("trigger-source-ai-prompt"),
        );
        list = list.child(card);
    }
    body.child(list)
}

// -- F5/F-120: read-only viewer for a named object's definition --------------

/// In-memory presentation state for one explicitly opened object. No durable
/// state, no execution path, and zero height until an object is selected.
#[derive(Default)]
pub(crate) struct ObjectSourceState {
    pub identity: Option<(String, String)>,
    pub kind: String,
    pub schema: String,
    pub name: String,
    pub qualified_name: String,
    pub source: Option<String>,
    pub error: Option<String>,
    pub loading: bool,
    pub generation: u64,
}

pub(crate) fn invalidate_object_source(state: &mut ObjectSourceState) {
    state.identity = None;
    state.kind.clear();
    state.schema.clear();
    state.name.clear();
    state.qualified_name.clear();
    state.source = None;
    state.error = None;
    state.loading = false;
}

pub(crate) fn object_source_view(state: &ObjectSourceState, k: &rune_kit::Kit) -> El {
    if state.identity.is_none() {
        return el().key("object-source-empty").h(0.0);
    }
    let mut body = col()
        .key("object-source-view")
        .w_full()
        .gap(8.0)
        .padding(14.0)
        .radius(8.0)
        .fill(k.c.layer_02)
        .child(
            col()
                .w_full()
                .gap(3.0)
                .child(
                    text(format!("{} · {}", state.kind, state.name))
                        .font(TextStyle::new(17.0, 650.0))
                        .color(k.c.text_base),
                )
                .child(
                    text(format!(
                        "{} · read-only · never executed",
                        state.qualified_name
                    ))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap_anywhere(),
                ),
        );
    if state.loading {
        return body.child(
            text("Reading definition…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    }
    if let Some(error) = &state.error {
        return body.child(
            text(error)
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .w_full()
                .wrap_anywhere()
                .key("object-source-error-banner"),
        );
    }
    let Some(source) = &state.source else {
        return body.child(
            text("The bounded object-name catalog carries names only; no definition is available for this object kind.")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .w_full()
                .wrap_anywhere()
                .key("object-source-empty-body"),
        );
    };
    body = body.child(
        text(source)
            .font(k.ty.mono)
            .color(k.c.text_base)
            .w_full()
            .wrap_anywhere()
            .max_h(320.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .key("object-source-text"),
    );
    let copy = source.clone();
    let prompt = object_ai_prompt(&state.kind, &state.qualified_name, Vec::new(), source);
    body.child(
        row()
            .w_full()
            .gap(8.0)
            .child(
                Button::new("Copy definition")
                    .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                        tx.copy(copy.clone());
                    })
                    .build(k)
                    .key("object-source-copy"),
            )
            .child(
                Button::new("Copy prompt for AI")
                    .variant(ButtonVariant::Ghost)
                    .help("Copy a focused explanation prompt for this definition")
                    .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                        tx.copy(prompt.clone());
                    })
                    .build(k)
                    .key("object-source-ai-prompt"),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overview::schema_diagnostics::TriggerState;
    use my_dbms_ffi::triggers::TriggerRecord;
    use rune::{Cx, Env, Runtime};
    use rune_kit::Kit;

    fn mounted_finding_prompt(scan: ScanState) -> String {
        fn view_fn(state: &State, _: &mut Cx<State>) -> El {
            view(&state.overview.scan, &Kit::neutral(true))
        }
        let state = State {
            overview: crate::overview::OverviewState {
                scan,
                ..crate::overview::OverviewState::default()
            },
            ..State::default()
        };
        let mut runtime = Runtime::new(state, view_fn, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("schema-scan-ai-0"))
            .expect("mounted schema AI prompt button")
            .rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(x, y);
        runtime.frame(0.1);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        clipboard.text().unwrap_or_default().to_string()
    }

    #[test]
    fn schema_finding_ai_prompt_button_mounts_with_bounded_redacted_context() {
        let secret = "password=supersecret123xyz";
        let scan = ScanState {
            identity: Some(("profile-a".into(), "tenant_a".into())),
            data: Some(my_dbms_ffi::SchemaScanRecord {
                findings: vec![SchemaFindingRecord {
                    check_id: "missing-index".into(),
                    severity: SchemaFindingSeverity::Warning,
                    object_name: "events".into(),
                    explanation: "The events table has no index on created_at.".into(),
                    suggested_sql: Some(format!("CREATE INDEX ix_created_at -- {secret}")),
                }],
                tables_examined: 12,
                rows_examined: 3400,
                truncated: false,
            }),
            ..ScanState::default()
        };
        let prompt = mounted_finding_prompt(scan);
        assert!(prompt.starts_with("# Understand this schema finding\n"));
        assert!(prompt.contains("Table: events"));
        assert!(prompt.contains("Database: tenant_a"));
        assert!(prompt.contains("The events table has no index"));
        assert!(prompt.contains("Tables examined: 12"));
        assert!(prompt.contains("Rows examined: 3400"));
        assert!(prompt.contains("Explain this schema finding in beginner terms"));
        assert!(prompt.contains("[redacted]"));
        assert!(!prompt.contains("supersecret123xyz"));
    }

    fn click_and_read(
        state: State,
        view_fn: fn(&State, &mut Cx<State>) -> El,
        key: &str,
    ) -> String {
        let mut runtime = Runtime::new(state, view_fn, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("mounted prompt button {key}"))
            .rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(x, y);
        runtime.frame(0.1);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        clipboard.text().unwrap_or_default().to_string()
    }

    fn trigger_view_fn(state: &State, _: &mut Cx<State>) -> El {
        triggers_view(&state.overview.triggers, &Kit::neutral(true))
    }

    fn object_view_fn(state: &State, _: &mut Cx<State>) -> El {
        object_source_view(&state.overview.object_source, &Kit::neutral(true))
    }

    #[test]
    fn trigger_ai_prompt_button_mounts_with_bounded_redacted_source() {
        let pii = "jane.doe@example.com";
        let mut s = State::default();
        s.overview.triggers = TriggerState {
            data: Some(vec![TriggerRecord {
                name: "trg_after_update".into(),
                event: "UPDATE".into(),
                timing: "AFTER".into(),
                orientation: "ROW".into(),
                source: format!("SET NEW.owner = '{pii}'"),
                source_truncated: false,
            }]),
            identity: Some(("profile-a".into(), "tenant_a".into(), "events".into())),
            ..TriggerState::default()
        };
        let prompt = click_and_read(s, trigger_view_fn, "trigger-source-ai-prompt");
        assert!(prompt.starts_with("# Understand this database object\n"));
        assert!(prompt.contains("Kind: TRIGGER"));
        assert!(prompt.contains("Object: `tenant_a`.`trg_after_update`"));
        assert!(prompt.contains("Timing: AFTER"));
        assert!(prompt.contains("Event: UPDATE"));
        assert!(prompt.contains("Orientation: ROW"));
        assert!(prompt.contains("SET NEW.owner ="));
        assert!(prompt.contains("when it runs"));
        assert!(prompt.contains("side effects"));
        assert!(prompt.contains("[redacted]"));
        assert!(!prompt.contains(pii));
    }

    #[test]
    fn object_source_ai_prompt_button_mounts_with_bounded_redacted_definition() {
        let pii = "jane.doe@example.com";
        let mut s = State::default();
        s.overview.object_source = ObjectSourceState {
            identity: Some(("p".into(), "tenant".into())),
            kind: "VIEW".into(),
            name: "active_users".into(),
            qualified_name: "`tenant`.`active_users`".into(),
            source: Some(format!(
                "CREATE VIEW active_users AS SELECT '{pii}' AS owner_email"
            )),
            ..ObjectSourceState::default()
        };
        let prompt = click_and_read(s, object_view_fn, "object-source-ai-prompt");
        assert!(prompt.starts_with("# Understand this database object\n"));
        assert!(prompt.contains("Kind: VIEW"));
        assert!(prompt.contains("Object: `tenant`.`active_users`"));
        assert!(prompt.contains("CREATE VIEW active_users"));
        assert!(prompt.contains("plain English"));
        assert!(prompt.contains("when it runs"));
        assert!(prompt.contains("[redacted]"));
        assert!(!prompt.contains(pii));
    }

    fn test_view(state: &TriggerState, _cx: &mut Cx<TriggerState>) -> El {
        triggers_view(state, &Kit::neutral(true))
    }

    fn render(state: TriggerState) -> Vec<String> {
        let mut runtime =
            rune::Runtime::new(state, test_view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime
            .elements()
            .iter()
            .filter_map(|element| element.text.as_deref().map(str::to_owned))
            .collect()
    }

    fn state_with(triggers: Vec<TriggerRecord>) -> TriggerState {
        TriggerState {
            data: Some(triggers),
            identity: Some(("profile-a".into(), "tenant_a".into(), "events".into())),
            ..TriggerState::default()
        }
    }

    #[test]
    fn no_trigger_read_renders_no_geometry_and_no_text() {
        let texts = render(TriggerState::default());
        assert!(
            texts.is_empty(),
            "an untouched table has no trigger section"
        );
    }

    #[test]
    fn empty_result_renders_a_small_notice_only_after_an_explicit_read() {
        let texts = render(state_with(Vec::new()));
        assert!(texts
            .iter()
            .any(|text| text.contains("No triggers are defined")));
        assert!(texts.iter().any(|text| text.contains("Triggers · events")));
    }

    #[test]
    fn trigger_source_is_shown_read_only_alongside_its_metadata() {
        let texts = render(state_with(vec![TriggerRecord {
            name: "trg_after_update".into(),
            event: "UPDATE".into(),
            timing: "AFTER".into(),
            orientation: "ROW".into(),
            source: "SET NEW.updated_at = NOW()".into(),
            source_truncated: false,
        }]));
        assert!(texts.iter().any(|text| text.contains("trg_after_update")));
        assert!(texts.iter().any(|text| text.contains("AFTER UPDATE · ROW")));
        assert!(texts
            .iter()
            .any(|text| text.contains("SET NEW.updated_at = NOW()")));
        assert!(texts.iter().any(|text| text.contains("Copy source")));
    }

    #[test]
    fn error_and_unavailable_states_render_distinct_banners() {
        let mut error_state = state_with(Vec::new());
        error_state.error = Some("Triggers could not be read in time. Try again.".into());
        let error_texts = render(error_state);
        assert!(error_texts
            .iter()
            .any(|text| text.contains("could not be read in time")));

        let mut unavailable = state_with(Vec::new());
        unavailable.unavailable = true;
        let unavailable_texts = render(unavailable);
        assert!(unavailable_texts
            .iter()
            .any(|text| text.contains("unavailable")));
        assert!(!unavailable_texts
            .iter()
            .any(|text| text.contains("could not be read in time")));
    }

    fn render_object(state: ObjectSourceState) -> Vec<String> {
        fn test_view(state: &ObjectSourceState, _: &mut Cx<ObjectSourceState>) -> El {
            object_source_view(state, &Kit::neutral(true))
        }
        let mut runtime =
            rune::Runtime::new(state, test_view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime
            .elements()
            .iter()
            .filter_map(|element| element.text.as_deref().map(str::to_owned))
            .collect()
    }

    #[test]
    fn unopened_object_source_has_no_geometry_and_no_text() {
        assert!(render_object(ObjectSourceState::default()).is_empty());
    }

    #[test]
    fn named_object_shows_only_metadata_when_the_catalog_carried_no_body() {
        let texts = render_object(ObjectSourceState {
            identity: Some(("p".into(), "tenant".into())),
            kind: "ROUTINE".into(),
            name: "calculate_tax".into(),
            qualified_name: "`tenant`.`calculate_tax`".into(),
            ..ObjectSourceState::default()
        });
        assert!(texts
            .iter()
            .any(|text| text.contains("ROUTINE · calculate_tax")));
        assert!(texts.iter().any(|text| text.contains("names only")));
        assert!(!texts.iter().any(|text| text.contains("Copy definition")));
    }

    #[test]
    fn fetched_view_definition_is_shown_read_only() {
        let texts = render_object(ObjectSourceState {
            identity: Some(("p".into(), "tenant".into())),
            kind: "VIEW".into(),
            name: "active_users".into(),
            qualified_name: "`tenant`.`active_users`".into(),
            source: Some("CREATE VIEW active_users AS SELECT id FROM users".into()),
            ..ObjectSourceState::default()
        });
        assert!(texts
            .iter()
            .any(|text| text.contains("CREATE VIEW active_users")));
        assert!(texts.iter().any(|text| text.contains("Copy definition")));
        assert!(!texts.iter().any(|text| text.contains("names only")));
    }

    fn schema_view_fn(state: &State, _: &mut Cx<State>) -> El {
        view(&state.overview.scan, &Kit::neutral(true))
    }

    fn schema_texts(scan: ScanState) -> Vec<String> {
        let state = State {
            overview: crate::overview::OverviewState {
                scan,
                ..crate::overview::OverviewState::default()
            },
            ..State::default()
        };
        let mut runtime = Runtime::new(state, schema_view_fn, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime
            .elements()
            .iter()
            .filter_map(|element| element.text.as_deref().map(str::to_owned))
            .collect()
    }

    fn warning() -> SchemaFindingRecord {
        SchemaFindingRecord {
            check_id: "missing-index".into(),
            severity: SchemaFindingSeverity::Warning,
            object_name: "events".into(),
            explanation: "No index on created_at.".into(),
            suggested_sql: Some("CREATE INDEX ix ON events(created_at)".into()),
        }
    }

    #[test]
    fn schema_view_renders_every_bounded_state() {
        let loading = schema_texts(ScanState {
            loading: true,
            ..ScanState::default()
        });
        assert!(loading
            .iter()
            .any(|t| t.contains("Scanning schema metadata")));

        let unavailable = schema_texts(ScanState {
            unavailable: true,
            ..ScanState::default()
        });
        assert!(unavailable
            .iter()
            .any(|t| t.contains("Use Scan schema again")));

        let error = schema_texts(ScanState {
            error: Some("Scan failed".into()),
            ..ScanState::default()
        });
        assert!(error.iter().any(|t| t == "Scan failed"));

        let idle = schema_texts(ScanState::default());
        assert!(idle.iter().any(|t| t.contains("No scan yet")));

        let empty = schema_texts(ScanState {
            data: Some(my_dbms_ffi::SchemaScanRecord {
                findings: Vec::new(),
                tables_examined: 7,
                rows_examined: 0,
                truncated: false,
            }),
            ..ScanState::default()
        });
        assert!(empty.iter().any(|t| t == "No findings in 7 tables."));
    }

    #[test]
    fn schema_view_groups_findings_and_marks_truncation() {
        let notice = SchemaFindingRecord {
            check_id: "notice-check".into(),
            severity: SchemaFindingSeverity::Notice,
            object_name: "users".into(),
            explanation: "Notice text".into(),
            suggested_sql: None,
        };
        let texts = schema_texts(ScanState {
            data: Some(my_dbms_ffi::SchemaScanRecord {
                findings: vec![warning(), notice],
                tables_examined: 3,
                rows_examined: 42,
                truncated: true,
            }),
            ..ScanState::default()
        });
        assert!(texts.iter().any(|t| t == "Warnings · 1"));
        assert!(texts.iter().any(|t| t == "Notices · 1"));
        assert!(texts.iter().any(|t| t.contains("No index on created_at")));
        assert!(texts.iter().any(|t| t.contains("Notice text")));
        assert!(texts.iter().any(|t| t.contains("omitted; the scan")));
    }

    #[test]
    fn schema_suggested_sql_copy_button_is_mounted_and_copies_the_ddl() {
        let state = State {
            overview: crate::overview::OverviewState {
                scan: ScanState {
                    data: Some(my_dbms_ffi::SchemaScanRecord {
                        findings: vec![warning()],
                        tables_examined: 1,
                        rows_examined: 1,
                        truncated: false,
                    }),
                    ..ScanState::default()
                },
                ..crate::overview::OverviewState::default()
            },
            ..State::default()
        };
        assert_eq!(
            click_and_read(state, schema_view_fn, "schema-scan-copy-0"),
            "CREATE INDEX ix ON events(created_at)"
        );
    }

    #[test]
    fn trigger_loading_missing_data_and_truncated_source_are_rendered() {
        let loading = render(TriggerState {
            loading: true,
            ..TriggerState::default()
        });
        assert!(loading
            .iter()
            .any(|t| t.contains("Reading trigger metadata")));

        let no_data = render(TriggerState {
            identity: Some(("p".into(), "db".into(), "t".into())),
            ..TriggerState::default()
        });
        assert!(no_data
            .iter()
            .any(|t| t.contains("No trigger metadata was read")));

        let mut truncated = state_with(vec![TriggerRecord {
            name: "trg".into(),
            event: "INSERT".into(),
            timing: "BEFORE".into(),
            orientation: "ROW".into(),
            source: "BEGIN".into(),
            source_truncated: true,
        }]);
        truncated.identity = None;
        let texts = render(truncated);
        assert!(texts
            .iter()
            .any(|t| t.contains("truncated by the bounded read")));
        assert!(texts.iter().any(|t| t.contains("trg")));
    }

    #[test]
    fn object_source_loading_error_and_invalidation_are_rendered() {
        let loading = render_object(ObjectSourceState {
            identity: Some(("p".into(), "db".into())),
            loading: true,
            ..ObjectSourceState::default()
        });
        assert!(loading.iter().any(|t| t.contains("Reading definition")));

        let error = render_object(ObjectSourceState {
            identity: Some(("p".into(), "db".into())),
            error: Some("Definition unavailable".into()),
            ..ObjectSourceState::default()
        });
        assert!(error.iter().any(|t| t == "Definition unavailable"));

        let mut state = ObjectSourceState {
            identity: Some(("p".into(), "db".into())),
            kind: "VIEW".into(),
            schema: "dbo".into(),
            name: "v".into(),
            qualified_name: "`db`.`v`".into(),
            source: Some("CREATE VIEW v AS SELECT 1".into()),
            error: Some("stale".into()),
            loading: true,
            generation: 9,
        };
        invalidate_object_source(&mut state);
        assert_eq!(state.identity, None);
        assert!(state.kind.is_empty() && state.schema.is_empty());
        assert!(state.name.is_empty() && state.qualified_name.is_empty());
        assert!(state.source.is_none() && state.error.is_none());
        assert!(!state.loading);
        assert!(render_object(state).is_empty());
    }

    #[test]
    fn trigger_and_object_copy_buttons_carry_the_exact_bounded_source() {
        let mut s = State::default();
        s.overview.triggers = state_with(vec![TriggerRecord {
            name: "trg_copy".into(),
            event: "UPDATE".into(),
            timing: "AFTER".into(),
            orientation: "ROW".into(),
            source: "SET NEW.x = 1".into(),
            source_truncated: false,
        }]);
        assert_eq!(
            click_and_read(s, trigger_view_fn, "trigger-copy-trg_copy"),
            "SET NEW.x = 1"
        );

        let mut s = State::default();
        s.overview.object_source = ObjectSourceState {
            identity: Some(("p".into(), "db".into())),
            kind: "VIEW".into(),
            name: "v".into(),
            qualified_name: "`db`.`v`".into(),
            source: Some("CREATE VIEW v AS SELECT 1".into()),
            ..ObjectSourceState::default()
        };
        assert_eq!(
            click_and_read(s, object_view_fn, "object-source-copy"),
            "CREATE VIEW v AS SELECT 1"
        );
    }
}
