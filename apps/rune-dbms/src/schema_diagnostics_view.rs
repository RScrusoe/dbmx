//! Read-only presentation of the explicit schema diagnostics scan.
//!
//! Findings are grouped by severity and every suggested fix is copy-only text:
//! this view has no execution path and no durable state.

use crate::overview::schema_diagnostics::{scan_unavailable_message, suggestion_text, ScanState};
use crate::*;
use my_dbms_ffi::{SchemaFindingRecord, SchemaFindingSeverity};
use rune::{col, row, text, El, TextStyle};
use rune_kit::Button;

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
