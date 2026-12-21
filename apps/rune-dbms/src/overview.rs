//! Swift TableOverviewView port. Metadata requests run on workers.
use crate::*;
use rune::Icon;

#[path = "cross_tenant_compare.rs"]
pub(crate) mod cross_tenant_compare;
#[path = "cross_tenant_compare_view.rs"]
pub(crate) mod cross_tenant_compare_view;
#[path = "data_quality.rs"]
pub(crate) mod data_quality;
#[path = "data_quality_view.rs"]
pub(crate) mod data_quality_view;
#[path = "schema_diagnostics.rs"]
pub(crate) mod schema_diagnostics;
#[path = "schema_diagnostics_view.rs"]
pub(crate) mod schema_diagnostics_view;

static KEY_ICON: Icon = Icon {
    name: "overview-key",
    view: 16.0,
    body: r#"<circle cx="5.5" cy="5.5" r="3" fill="none" stroke="currentColor" stroke-width="1.5"/><path d="M7.6 7.6 13 13m-2.2 0h2.2v-2.2M10.4 10.4l1.5-1.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};
static BOLT_ICON: Icon = Icon {
    name: "overview-bolt",
    view: 16.0,
    body: r#"<path d="M9 1.5 3.5 9H8l-1.5 5.5L13 7H8.5L9 1.5Z" fill="currentColor"/>"#,
};
static COLUMNS_ICON: Icon = Icon {
    name: "overview-columns",
    view: 16.0,
    body: r#"<rect x="1.5" y="2.5" width="13" height="11" rx="1" stroke="currentColor"/><path d="M6 2.5v11M10.5 2.5v11" stroke="currentColor"/>"#,
};

/// The table identifier must keep a readable line even when the header actions
/// wrap onto a second row in a compact window.
const OVERVIEW_TITLE_MIN_WIDTH: f32 = 180.0;
const PROPERTY_MIN_WIDTH: f32 = 220.0;
const PROPERTY_LABEL_WIDTH: f32 = 110.0;
const COLUMN_NUMBER_WIDTH: f32 = 30.0;
const COLUMN_TYPE_WIDTH: f32 = 150.0;
const COLUMN_NULL_WIDTH: f32 = 55.0;
const COLUMN_KEY_WIDTH: f32 = 65.0;
const INDEX_TYPE_WIDTH: f32 = 90.0;
const INDEX_CARDINALITY_WIDTH: f32 = 115.0;
const CARDINALITY_HELP: &str =
    "roughly how many distinct values the index expects — higher means more selective";
const DATA_FREE_HELP: &str = "space MySQL may reclaim with OPTIMIZE TABLE";
const AVG_ROW_LENGTH_HELP: &str = "average stored bytes per row";
const BTREE_HELP: &str = "the usual balanced-tree index";
#[cfg(test)]
const COLUMN_FIXED_WIDTH: f32 =
    COLUMN_NUMBER_WIDTH + COLUMN_TYPE_WIDTH + COLUMN_NULL_WIDTH + COLUMN_KEY_WIDTH + 4.0 * 8.0;
#[cfg(test)]
const INDEX_FIXED_WIDTH: f32 = INDEX_TYPE_WIDTH + INDEX_CARDINALITY_WIDTH + 3.0 * 8.0;
#[derive(Default)]
pub(crate) struct OverviewState {
    pub data: Option<my_dbms_ffi::TableOverviewRecord>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: u64,
    /// Context the stored data (or in-flight request) belongs to. A mismatch
    /// with the active context means every field here belongs to another table.
    pub identity: Option<(String, String, String)>,
    /// Explicit, read-only schema scan. Never started automatically.
    pub scan: schema_diagnostics::ScanState,
    /// Explicit column data-quality profile. Memory-only, user-opened.
    pub data_quality: data_quality::DataQualityState,
    /// F4 phase 1: on-demand, read-only trigger source for one table.
    pub triggers: schema_diagnostics::TriggerState,
    /// F5/F-120: read-only definition of one object found by name.
    pub object_source: schema_diagnostics_view::ObjectSourceState,
}

pub(crate) fn overview_identity(s: &State) -> Option<(String, String, String)> {
    Some((s.profile.clone()?, s.database.clone()?, s.table.clone()?))
}

fn overview_is_current(s: &State) -> bool {
    s.overview.identity.is_some() && s.overview.identity == overview_identity(s)
}

/// Drop everything tied to the previous connection context. Every
/// table/database/profile (and tab) context change funnels through here so a
/// stale overview can never be shown under a new table name.
pub(crate) fn invalidate_overview(s: &mut State) {
    s.overview.data = None;
    s.overview.error = None;
    s.overview.loading = false;
    s.overview.identity = None;
    next_generation(&mut s.overview.generation);
    schema_diagnostics::invalidate(&mut s.overview.scan);
    schema_diagnostics::invalidate_triggers(&mut s.overview.triggers);
    schema_diagnostics_view::invalidate_object_source(&mut s.overview.object_source);
    cross_tenant_compare::invalidate(s);
    data_quality::invalidate(s);
}

fn complete_request(
    s: &mut State,
    identity: (String, String, String),
    generation: u64,
    result: Result<my_dbms_ffi::TableOverviewRecord, my_dbms_ffi::ExplorerError>,
) {
    if s.overview.generation != generation || s.overview.identity.as_ref() != Some(&identity) {
        // A newer request or an explicit invalidation already owns the pane.
        return;
    }
    if overview_identity(s).as_ref() != Some(&identity) {
        // The connection context changed without an overview invalidation
        // (for example a tab switch). Abandon the result instead of leaving a
        // spinner that can never complete for this context.
        s.overview.loading = false;
        return;
    }
    s.overview.loading = false;
    match result {
        Ok(data) => s.overview.data = Some(data),
        Err(_) => {
            s.overview.error =
                Some("Table metadata could not be loaded. Try Refresh metadata.".into())
        }
    }
}

pub(crate) fn request(s: &mut State) {
    s.route = Route::Overview;
    let Some(identity) = overview_identity(s) else {
        return;
    };
    let (Some(engine), Some(profile), Some(database), Some(table)) = (
        s.engine.clone(),
        s.profile.clone(),
        s.database.clone(),
        s.table.clone(),
    ) else {
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    let generation = next_generation(&mut s.overview.generation);
    s.overview.loading = true;
    s.overview.error = None;
    // A refresh of the same table keeps the loaded record on screen; only a
    // different context (or an explicit invalidation) clears it. This keeps the
    // overview readable while metadata reloads instead of blanking the page.
    if s.overview.identity.as_ref() != Some(&identity) {
        s.overview.data = None;
    }
    s.overview.identity = Some(identity.clone());
    std::thread::spawn(move || {
        let result = engine.table_overview(profile.clone(), database.clone(), table.clone());
        handle.update(move |s, _| complete_request(s, identity, generation, result));
    });
}
fn count(n: Option<u64>) -> String {
    n.map(grouped_count).unwrap_or_else(|| "—".into())
}
fn bytes(n: Option<u64>) -> String {
    let Some(value) = n.map(|value| value.min(i64::MAX as u64)) else {
        return "—".into();
    };
    if value == 0 {
        return "Zero kB".into();
    }
    if value < 1000 {
        return format!("{value} bytes");
    }
    const UNITS: [&str; 6] = ["kB", "MB", "GB", "TB", "PB", "EB"];
    let mut scaled = value as f64;
    let mut unit = 0;
    while scaled >= 1000.0 && unit < UNITS.len() - 1 {
        scaled /= 1000.0;
        unit += 1;
    }
    unit = unit.saturating_sub(1);
    // Foundation's file byte-count style grows precision with the unit:
    // no fraction for kB, one for MB, two from GB upward.
    let digits = match unit {
        0 => 0,
        1 => 1,
        _ => 2,
    };
    let rounded = format!("{scaled:.digits$}");
    let compact = if rounded.contains('.') {
        rounded.trim_end_matches('0').trim_end_matches('.')
    } else {
        &rounded
    };
    let (integer, fraction) = compact.split_once('.').unwrap_or((compact, ""));
    let parsed = integer.parse::<u64>();
    // Rounding can carry a value just under the next unit to 1000; promote
    // instead of surfacing a misleading "1,000 kB".
    if parsed == Ok(1000) {
        let next = (unit + 1).min(UNITS.len() - 1);
        return format!("1 {}", UNITS[next]);
    }
    let integer = parsed
        .map(grouped_count)
        .unwrap_or_else(|_| integer.to_owned());
    let number = if fraction.is_empty() {
        integer
    } else {
        format!("{integer}.{fraction}")
    };
    format!("{number} {}", UNITS[unit])
}
fn grouped_count(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            result.push(',');
        }
        result.push(ch);
    }
    result
}
fn character_set(collation: Option<&str>, charset: Option<&str>) -> Option<String> {
    match (charset, collation) {
        (Some(charset), Some(collation)) => Some(format!("{charset} / {collation}")),
        (Some(charset), None) => Some(charset.to_owned()),
        (None, Some(collation)) => Some(collation.to_owned()),
        (None, None) => None,
    }
}
fn property_value(value: Option<String>) -> String {
    value
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "—".into())
}
pub(crate) fn idle_description(table_name: &str) -> String {
    format!("Load schema, index, and table statistics for {table_name}.")
}
const IDLE_TITLE: &str = "Table overview is ready";
const LOADING_TITLE: &str = "Loading table overview…";
const LOADING_DESCRIPTION: &str = "This query is still running.";
const ERROR_TITLE: &str = "Couldn’t load table overview";
fn state_message(title: &str, description: String, k: &rune_kit::Kit) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(description).font(k.ty.small).color(k.c.text_muted))
}
fn cancel(s: &mut State) {
    invalidate_overview(s);
}
fn scan_request(s: &mut State) {
    schema_diagnostics::request(s, schema_diagnostics::ScanIntent::from_user_action());
}
fn compare_request(s: &mut State) {
    cross_tenant_compare::open(s, cross_tenant_compare::CompareIntent::from_user_action());
}
fn section_header(
    title: &str,
    subtitle: Option<&str>,
    glyph: &'static Icon,
    action: Option<El>,
    k: &rune_kit::Kit,
) -> El {
    let mut header = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(icon(glyph, 15.0).color(k.c.icon_base))
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base));
    if let Some(subtitle) = subtitle {
        header = header.child(text(subtitle).font(k.ty.small).color(k.c.text_muted));
    }
    if let Some(action) = action {
        header = header.child(el().grow(1.0)).child(action);
    }
    header
}

fn copy_action(text: String, label: &'static str, key: &'static str, k: &rune_kit::Kit) -> El {
    IconButton::new(&rune_theme_opencode::icons::COPY)
        .variant(IconButtonVariant::GhostMuted)
        .label(label)
        .help(label)
        .on_press_tx(move |s: &mut State, tx: &mut Tx| {
            tx.copy(text.clone());
            s.status = format!("{label} copied");
        })
        .build(k)
        .key(key)
}

fn columns_copy_text(data: &my_dbms_ffi::TableOverviewRecord) -> String {
    let mut text = String::from("name\tdata_type\tnullable\tkey\n");
    for column in &data.columns {
        text.push_str(&column.name);
        text.push('\t');
        text.push_str(&column.data_type);
        text.push('\t');
        text.push_str(if column.nullable { "YES" } else { "NO" });
        text.push('\t');
        text.push_str(&column.column_key);
        text.push('\n');
    }
    text
}

fn indexes_copy_text(data: &my_dbms_ffi::TableOverviewRecord) -> String {
    let mut text = String::from("name\tcolumns\tunique\tprimary\ttype\tcardinality\n");
    for index in &data.indexes {
        text.push_str(&index.name);
        text.push('\t');
        text.push_str(&index.columns.join(", "));
        text.push('\t');
        text.push_str(if index.is_unique { "YES" } else { "NO" });
        text.push('\t');
        text.push_str(if index.is_primary { "YES" } else { "NO" });
        text.push('\t');
        text.push_str(&index.index_type);
        text.push('\t');
        text.push_str(&count(index.cardinality));
        text.push('\n');
    }
    text
}

fn foreign_keys_copy_text(keys: &[(String, String, String)]) -> String {
    let mut text = String::from("column\treferenced_table\treferenced_column\n");
    for (column, table, referenced) in keys {
        text.push_str(column);
        text.push('\t');
        text.push_str(table);
        text.push('\t');
        text.push_str(referenced);
        text.push('\n');
    }
    text
}

/// Reads the in-memory foreign-key tier only; it never fetches metadata, so
/// rendering the overview cannot block on the database.
fn cached_foreign_keys(s: &State) -> Vec<(String, String, String)> {
    let (Some(engine), Some(profile), Some(database), Some(table)) =
        (&s.engine, &s.profile, &s.database, &s.table)
    else {
        return Vec::new();
    };
    engine
        .cached_foreign_keys_for_table(profile, database, table)
        .into_iter()
        .map(|key| (key.column, key.referenced_table, key.referenced_column))
        .collect()
}

/// The one access-mode pill. `key` lets each surface stay addressable while the
/// tone always comes from [`crate::theme::access_mode_tone`].
pub(crate) fn access_mode_badge(mode: ProfileAccessMode, k: &rune_kit::Kit, key: &str) -> El {
    access_mode_pill(mode, k, key, false)
}

/// The dot-only pill for the compact breadcrumb: the mode stays visible and
/// named in its help text without spending the label's width.
pub(crate) fn access_mode_badge_compact(
    mode: ProfileAccessMode,
    k: &rune_kit::Kit,
    key: &str,
) -> El {
    access_mode_pill(mode, k, key, true)
}

fn access_mode_pill(mode: ProfileAccessMode, k: &rune_kit::Kit, key: &str, compact: bool) -> El {
    let label = match mode {
        ProfileAccessMode::ReadOnly => "Read-only",
        ProfileAccessMode::ReadWrite => "Read-write",
    };
    let tint = crate::theme::access_mode_tone(mode, k);
    let mut pill = row()
        .center_y()
        .gap(if compact { 0.0 } else { 5.0 })
        .padding(if compact { 4.0 } else { 5.0 })
        .radius(6.0)
        .fill(k.alpha(tint, 0.14))
        .help(label)
        .child(text("●").font(k.ty.small).color(tint));
    if !compact {
        pill = pill.child(text(label).font(k.ty.small).color(tint));
    }
    pill.key(key)
}

pub(crate) fn view(s: &State, k: &rune_kit::Kit) -> El {
    view_body(s, k)
        .child(schema_diagnostics_view::triggers_view(
            &s.overview.triggers,
            k,
        ))
        .child(schema_diagnostics_view::object_source_view(
            &s.overview.object_source,
            k,
        ))
}

fn view_body(s: &State, k: &rune_kit::Kit) -> El {
    let mut body = col()
        .w_full()
        .max_w(1000.0)
        .gap(crate::theme::size::gap_lg)
        .padding(24.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        });
    body = body.child(
        row()
            .w_full()
            .center_y()
            .flex_wrap()
            .gap(10.0)
            .child(
                row()
                    .grow(1.0)
                    .min_w(OVERVIEW_TITLE_MIN_WIDTH)
                    .gap(10.0)
                    .child(
                        text("▦")
                            .font(TextStyle::new(21.0, 600.0))
                            .color(k.c.text_accent),
                    )
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(3.0)
                            .child(
                                text(s.table.as_deref().unwrap_or("Table overview"))
                                    .font(TextStyle::new(22.0, 650.0))
                                    .color(k.c.text_base)
                                    .w_full()
                                    .wrap()
                                    .key("overview-title"),
                            )
                            .child(
                                row()
                                    .center_y()
                                    .gap(8.0)
                                    .flex_wrap()
                                    .child(
                                        text(s.database.as_deref().unwrap_or(""))
                                            .grow(1.0)
                                            .min_w(0.0)
                                            .font(k.ty.small)
                                            .color(k.c.text_muted)
                                            .wrap_anywhere(),
                                    )
                                    .child(access_mode_badge(
                                        row_delete_host::access_mode(s),
                                        k,
                                        "overview-access-mode",
                                    )),
                            ),
                    ),
            )
            .child(
                row()
                    .center_y()
                    .gap(8.0)
                    .child(
                        Button::new(if s.overview.loading {
                            "Refreshing…"
                        } else {
                            "Refresh metadata"
                        })
                        .disabled(s.overview.loading || s.table.is_none())
                        .on_press(request)
                        .build(k)
                        .key("refresh-table-overview"),
                    )
                    .child(
                        Button::new("Scan schema")
                            .disabled(
                                s.overview.scan.loading
                                    || s.database.is_none()
                                    || s.engine.is_none(),
                            )
                            .on_press(scan_request)
                            .build(k)
                            .key("scan-schema-metadata"),
                    )
                    .child(
                        Button::new("Compare databases…")
                            .disabled(s.database.is_none() || s.databases.len() < 2)
                            .on_press(compare_request)
                            .build(k)
                            .key("compare-databases-trigger"),
                    ),
            ),
    );
    let state_block = |message: El, action: El| col().gap(10.0).child(message).child(action);
    if !overview_is_current(s) {
        return body
            .child(state_block(
                state_message(
                    IDLE_TITLE,
                    idle_description(s.table.as_deref().unwrap_or("this table")),
                    k,
                ),
                Button::new("Load Overview")
                    .on_press(request)
                    .build(k)
                    .self_start(),
            ))
            .child(schema_diagnostics_view::view(&s.overview.scan, k));
    }
    if s.overview.loading && s.overview.data.is_none() {
        return body
            .child(state_block(
                state_message(LOADING_TITLE, LOADING_DESCRIPTION.into(), k),
                Button::new("Cancel").on_press(cancel).build(k).self_start(),
            ))
            .child(schema_diagnostics_view::view(&s.overview.scan, k));
    }
    if let Some(error) = &s.overview.error {
        if s.overview.data.is_none() {
            return body
                .child(state_block(
                    state_message(ERROR_TITLE, error.clone(), k),
                    Button::new("Retry").on_press(request).build(k).self_start(),
                ))
                .child(schema_diagnostics_view::view(&s.overview.scan, k));
        }
    }
    let Some(data) = &s.overview.data else {
        return body
            .child(state_block(
                state_message(
                    IDLE_TITLE,
                    idle_description(s.table.as_deref().unwrap_or("this table")),
                    k,
                ),
                Button::new("Load Overview")
                    .on_press(request)
                    .build(k)
                    .self_start(),
            ))
            .child(schema_diagnostics_view::view(&s.overview.scan, k));
    };
    if s.overview.loading {
        body = body.child(
            text("Refreshing metadata…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    } else if let Some(error) = &s.overview.error {
        body = body.child(text(error.clone()).font(k.ty.small).color(k.c.warning.fg));
    }
    let stats = &data.stats;
    let mut cards = row().w_full().flex_wrap().gap(12.0);
    let mut card_data = vec![(
        "Estimated rows",
        count(stats.estimated_rows),
        if stats.estimated_rows.is_some() {
            "Information schema estimate"
        } else {
            "Not reported"
        },
    )];
    if let Some(next) = stats.auto_increment_next {
        card_data.push((
            "Auto-increment next",
            count(Some(next)),
            "Next AUTO_INCREMENT value",
        ));
    }
    card_data.extend([
        (
            "Columns",
            count(Some(data.columns.len() as u64)),
            "In ordinal order",
        ),
        (
            "Indexes",
            count(Some(data.indexes.len() as u64)),
            if data.indexes.is_empty() {
                "None reported"
            } else {
                "Named definitions"
            },
        ),
        (
            "Nullable columns",
            count(Some(
                data.columns.iter().filter(|c| c.nullable).count() as u64
            )),
            "May contain NULL",
        ),
    ]);
    for (label, value, detail) in card_data {
        cards = cards.child(
            col()
                .w(160.0)
                .gap(8.0)
                .padding(16.0)
                .radius(8.0)
                .fill(k.c.layer_02)
                .child(
                    text(label)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(value)
                        .font(TextStyle::new(22.0, 650.0))
                        .color(k.c.text_base),
                )
                .child(
                    text(detail)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .w_full()
                        .wrap()
                        .wrap_anywhere(),
                ),
        );
    }
    body = body.child(cards).child(section_header(
        "Table properties",
        None,
        &rune_theme_opencode::icons::INFO,
        None,
        k,
    ));
    let mut properties = row().w_full().flex_wrap().gap(14.0);
    for (label, value) in [
        ("Storage engine", stats.engine.clone()),
        (
            "Charset / collation",
            character_set(stats.collation.as_deref(), stats.charset.as_deref()),
        ),
        ("Row format", stats.row_format.clone()),
        ("Data size", Some(bytes(stats.data_length))),
        ("Index size", Some(bytes(stats.index_length))),
        (
            "Total size",
            Some(bytes(
                stats
                    .data_length
                    .zip(stats.index_length)
                    .map(|(d, i)| d.saturating_add(i)),
            )),
        ),
        ("Avg row length", Some(bytes(stats.avg_row_length))),
        ("Data free (reclaimable)", Some(bytes(stats.data_free))),
        ("Created", stats.created_at.clone()),
        ("Updated", stats.updated_at.clone()),
    ] {
        properties = properties.child(
            row()
                .grow(1.0)
                .min_w(PROPERTY_MIN_WIDTH)
                .max_w(460.0)
                .gap(8.0)
                .padding(8.0)
                .radius(6.0)
                .fill(k.c.layer_02)
                .child({
                    let label_name = label;
                    let label = text(label)
                        .w(PROPERTY_LABEL_WIDTH)
                        .color(k.c.text_muted)
                        .wrap();
                    match label_name {
                        "Avg row length" => label.help(AVG_ROW_LENGTH_HELP),
                        "Data free (reclaimable)" => label.help(DATA_FREE_HELP),
                        _ => label,
                    }
                })
                .child(
                    text(property_value(value))
                        .grow(1.0)
                        .min_w(0.0)
                        .color(k.c.text_base)
                        // Wrap only at whitespace so identifiers such as
                        // `utf8mb4_0900_ai_ci` stay whole across lines.
                        .wrap(),
                ),
        );
    }
    let mut properties_block = col().w_full().gap(14.0).child(properties);
    if let Some(comment) = stats.comment.as_deref().filter(|value| !value.is_empty()) {
        properties_block = properties_block
            .child(el().role("separator").h(1.0).w_full().fill(k.c.border_base))
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(12.0)
                    .child(text("Comment").w(150.0).color(k.c.text_muted))
                    .child(
                        text(comment)
                            .grow(1.0)
                            .min_w(0.0)
                            .color(k.c.text_base)
                            .wrap_anywhere(),
                    ),
            );
    }
    body = body.child(properties_block);
    body = body.child(section_header(
        "Columns",
        Some(&format!("{} columns", data.columns.len())),
        &COLUMNS_ICON,
        Some(copy_action(
            columns_copy_text(data),
            "Copy columns",
            "copy-overview-columns",
            k,
        )),
        k,
    ));
    body = body.child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(text("#").w(COLUMN_NUMBER_WIDTH))
            .child(text("Name").grow(1.0).min_w(0.0))
            .child(text("Data type").w(COLUMN_TYPE_WIDTH).min_w(0.0))
            .child(text("Null").w(COLUMN_NULL_WIDTH))
            .child(text("Key").w(COLUMN_KEY_WIDTH)),
    );
    for (index, column) in data.columns.iter().enumerate() {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(
                    text((index + 1).to_string())
                        .w(COLUMN_NUMBER_WIDTH)
                        .color(k.c.text_muted),
                )
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(7.0)
                        .child(
                            text(&column.name)
                                .grow(1.0)
                                .min_w(0.0)
                                .color(k.c.text_base)
                                .wrap_anywhere(),
                        )
                        .child(if column.is_auto_increment {
                            text("AUTO")
                                .font(k.ty.small)
                                .color(k.c.text_accent)
                                .px(5.0)
                                .py(2.0)
                                .radius(8.0)
                                .fill(k.alpha(k.c.text_accent, 0.15))
                        } else {
                            text("")
                        }),
                )
                .child(
                    text(&column.data_type)
                        .w(COLUMN_TYPE_WIDTH)
                        .min_w(0.0)
                        .color(k.c.text_muted)
                        .wrap_anywhere(),
                )
                .child(
                    text(if column.nullable { "YES" } else { "NO" })
                        .w(COLUMN_NULL_WIDTH)
                        .color(if column.nullable {
                            k.c.text_muted
                        } else {
                            k.c.text_base
                        }),
                )
                .child(
                    text(if column.column_key.is_empty() {
                        "—"
                    } else {
                        &column.column_key
                    })
                    .w(COLUMN_KEY_WIDTH)
                    .color(if column.column_key == "PRI" {
                        k.c.warning.fg
                    } else {
                        k.c.text_muted
                    }),
                ),
        );
    }
    body = body.child(section_header(
        "Indexes",
        Some(&format!("{} definitions", data.indexes.len())),
        &BOLT_ICON,
        Some(copy_action(
            indexes_copy_text(data),
            "Copy indexes",
            "copy-overview-indexes",
            k,
        )),
        k,
    ));
    if data.indexes.is_empty() {
        body = body.child(text("No indexes were reported for this table.").color(k.c.text_muted));
    }
    if !data.indexes.is_empty() {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(text("Name").grow(1.0).min_w(0.0))
                .child(text("Columns").grow(1.0).min_w(0.0))
                .child(text("Type").w(INDEX_TYPE_WIDTH))
                .child(
                    text("Cardinality (est.)")
                        .w(INDEX_CARDINALITY_WIDTH)
                        .help(CARDINALITY_HELP),
                ),
        );
    }
    for index in &data.indexes {
        let mut name = row()
            .grow(1.0)
            .min_w(0.0)
            .gap(7.0)
            .child(
                icon(
                    if index.is_primary {
                        &KEY_ICON
                    } else {
                        &BOLT_ICON
                    },
                    13.0,
                )
                .color(if index.is_primary {
                    k.c.warning.fg
                } else {
                    k.c.text_muted
                }),
            )
            .child(
                text(&index.name)
                    .grow(1.0)
                    .min_w(0.0)
                    .color(k.c.text_base)
                    .wrap_anywhere(),
            );
        if index.is_unique {
            name = name.child(text("UNIQUE").font(k.ty.small).color(k.c.text_muted));
        }
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(name)
                .child(
                    text(index.columns.join(", "))
                        .grow(1.0)
                        .min_w(0.0)
                        .color(k.c.text_muted)
                        .wrap_anywhere(),
                )
                .child({
                    let index_type = text(&index.index_type)
                        .w(INDEX_TYPE_WIDTH)
                        .min_w(0.0)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap_anywhere();
                    if index.index_type.eq_ignore_ascii_case("BTREE") {
                        index_type.help(BTREE_HELP)
                    } else {
                        index_type
                    }
                })
                .child(
                    text(count(index.cardinality))
                        .w(INDEX_CARDINALITY_WIDTH)
                        .min_w(0.0)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap_anywhere(),
                ),
        );
    }
    let foreign_keys = cached_foreign_keys(s);
    body = body.child(section_header(
        "Foreign keys",
        Some(&format!("{} relations", foreign_keys.len())),
        &KEY_ICON,
        Some(copy_action(
            foreign_keys_copy_text(&foreign_keys),
            "Copy foreign keys",
            "copy-overview-foreign-keys",
            k,
        )),
        k,
    ));
    if foreign_keys.is_empty() {
        body =
            body.child(text("No foreign keys were reported for this table.").color(k.c.text_muted));
    } else {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(text("Column").grow(1.0).min_w(0.0))
                .child(text("References").grow(1.0).min_w(0.0)),
        );
        for (column, referenced_table, referenced_column) in &foreign_keys {
            body = body.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .child(
                        text(column)
                            .grow(1.0)
                            .min_w(0.0)
                            .color(k.c.text_base)
                            .wrap_anywhere(),
                    )
                    .child(
                        text(format!("{referenced_table}.{referenced_column}"))
                            .grow(1.0)
                            .min_w(0.0)
                            .color(k.c.text_muted)
                            .wrap_anywhere(),
                    ),
            );
        }
    }
    body.child(schema_diagnostics_view::view(&s.overview.scan, k))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_estimates_are_not_zero() {
        assert_eq!(count(None), "—");
        assert_eq!(count(Some(0)), "0");
        assert_eq!(count(Some(1_234_567)), "1,234,567");
    }
    #[test]
    fn byte_units() {
        assert_eq!(bytes(None), "—");
        assert_eq!(bytes(Some(0)), "Zero kB");
        assert_eq!(bytes(Some(512)), "512 bytes");
        assert_eq!(bytes(Some(1024)), "1 kB");
        assert_eq!(bytes(Some(1_500)), "2 kB");
        assert_eq!(bytes(Some(4_096)), "4 kB");
        assert_eq!(bytes(Some(1_048_576)), "1 MB");
        assert_eq!(bytes(Some(1_572_864)), "1.6 MB");
        assert_eq!(bytes(Some(1_073_741_824)), "1.07 GB");
        assert_eq!(bytes(Some(1_099_511_627_776)), "1.1 TB");
        assert_eq!(bytes(Some(u64::MAX)), "9,223.37 PB");
    }
    #[test]
    fn byte_rounding_promotes_unit() {
        assert_eq!(bytes(Some(999_999)), "1 MB");
        assert_eq!(bytes(Some(999_999_999)), "1 GB");
        assert_eq!(bytes(Some(999_999_999_999)), "1 TB");
    }
    #[test]
    fn charset_and_idle_copy_match_swift() {
        assert_eq!(
            character_set(Some("utf8mb4_0900_ai_ci"), Some("utf8mb4")),
            Some("utf8mb4 / utf8mb4_0900_ai_ci".into())
        );
        assert_eq!(character_set(None, Some("latin1")), Some("latin1".into()));
        assert_eq!(character_set(Some("utf8mb4"), None), Some("utf8mb4".into()));
        assert_eq!(character_set(None, None), None);
        assert_eq!(property_value(None), "—");
        assert_eq!(property_value(Some(String::new())), "—");
        assert_eq!(
            idle_description("`odd table`"),
            "Load schema, index, and table statistics for `odd table`."
        );
    }

    #[test]
    fn overview_state_copy_matches_swift() {
        assert_eq!(IDLE_TITLE, "Table overview is ready");
        assert_eq!(LOADING_TITLE, "Loading table overview…");
        assert_eq!(LOADING_DESCRIPTION, "This query is still running.");
        assert_eq!(ERROR_TITLE, "Couldn’t load table overview");
    }

    #[test]
    fn compact_overview_keeps_the_table_title_on_one_readable_line() {
        let mut s = installed_state();
        s.table = Some("fixture_events".into());
        s.overview.data = None;
        s.overview.identity = None;
        let mut runtime =
            rune::Runtime::new(s, crate::view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        let title = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("overview-title"))
            .expect("table title")
            .rect;
        assert!(
            title[2] >= OVERVIEW_TITLE_MIN_WIDTH - 1.0,
            "title needs room for the identifier: {title:?}"
        );
        assert!(
            title[3] <= 40.0,
            "title must not degrade to one character per line: {title:?}"
        );
    }

    #[test]
    fn compact_overview_keeps_access_badge_visible_with_a_long_database_name() {
        let mut s = installed_state();
        s.database =
            Some("tenant_with_a_long_database_identifier_that_must_wrap_at_narrow_widths".into());
        let mut runtime =
            rune::Runtime::new(s, crate::view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        let badge = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("overview-access-mode"))
            .expect("access mode badge");
        assert!(
            badge.rect[2] > 0.0 && badge.rect[3] > 0.0,
            "badge: {:?}",
            badge.rect
        );
        assert!(
            badge.rect[0] + badge.rect[2] <= 900.0,
            "badge must remain inside the compact workspace: {:?}",
            badge.rect
        );
    }

    #[test]
    fn overview_tables_and_property_cards_fit_narrow_content() {
        // A 900-point app window leaves more than this after its sidebar and
        // content padding; fixed table fields therefore cannot force scrolling.
        assert!(PROPERTY_MIN_WIDTH <= 240.0);
        assert!(COLUMN_FIXED_WIDTH <= 360.0);
        assert!(INDEX_FIXED_WIDTH <= 240.0);
    }

    fn installed_state() -> State {
        let mut s = State::default();
        crate::tabs_host::initialize(&mut s, None);
        s.route = Route::Overview;
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        s.table = Some("table_a".into());
        s.overview.identity = overview_identity(&s);
        s.overview.generation = 7;
        s.overview.data = Some(my_dbms_ffi::TableOverviewRecord {
            columns: vec![],
            indexes: vec![],
            stats: my_dbms_ffi::TableStatsRecord {
                engine: Some("STALE_ENGINE_MARKER".into()),
                collation: None,
                comment: None,
                estimated_rows: Some(42),
                data_length: None,
                index_length: None,
                created_at: None,
                updated_at: None,
                data_free: None,
                avg_row_length: None,
                row_format: None,
                charset: None,
                auto_increment_next: None,
            },
        });
        s
    }

    fn rendered_text(s: State) -> Vec<String> {
        let mut runtime =
            rune::Runtime::new(s, crate::view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime
            .elements()
            .iter()
            .filter_map(|element| element.text.as_deref().map(str::to_owned))
            .collect()
    }

    #[test]
    fn switching_table_clears_stale_overview_and_shows_idle() {
        let mut s = installed_state();
        assert!(overview_is_current(&s));

        crate::choose_table(&mut s, "table_b".into(), false);

        assert!(s.overview.data.is_none());
        assert!(s.overview.error.is_none());
        assert!(!s.overview.loading);
        assert!(s.overview.identity.is_none());
        assert!(!overview_is_current(&s));
        let texts = rendered_text(s);
        assert!(texts.iter().any(|text| text.contains(IDLE_TITLE)));
        assert!(!texts
            .iter()
            .any(|text| text.contains("STALE_ENGINE_MARKER")));
    }

    #[test]
    fn stale_in_flight_completion_cannot_install_data_under_new_table() {
        let mut s = installed_state();
        s.overview.data = None;
        s.overview.loading = true;
        let stale_identity = overview_identity(&s).unwrap();
        let stale_generation = s.overview.generation;

        // A table switch invalidates: the stale worker result is rejected and
        // must not leave a spinner or metadata behind.
        crate::choose_table(&mut s, "table_b".into(), false);
        complete_request(
            &mut s,
            stale_identity.clone(),
            stale_generation,
            Ok(installed_state().overview.data.unwrap()),
        );
        assert!(s.overview.data.is_none());
        assert!(!s.overview.loading);
        assert!(s.overview.identity.is_none());
    }

    #[test]
    fn context_change_without_invalidation_clears_loading_and_cannot_install_stale_data() {
        let mut s = installed_state();
        s.overview.data = None;
        s.overview.loading = true;
        let stale_identity = overview_identity(&s).unwrap();
        let stale_generation = s.overview.generation;

        // Tab switches change the shared context outside this module. The
        // completion must abandon its result rather than strand loading=true.
        s.table = Some("table_b".into());
        assert!(!overview_is_current(&s));
        complete_request(
            &mut s,
            stale_identity.clone(),
            stale_generation,
            Ok(installed_state().overview.data.unwrap()),
        );
        assert!(s.overview.data.is_none());
        assert!(!s.overview.loading);

        // Returning to the original table must not resurrect the stale result:
        // the pane is idle and the user has an explicit Load Overview action.
        s.table = Some("table_a".into());
        assert!(overview_is_current(&s));
        assert!(s.overview.data.is_none());
        let texts = rendered_text(s);
        assert!(texts.iter().any(|text| text.contains(IDLE_TITLE)));
        assert!(!texts
            .iter()
            .any(|text| text.contains("STALE_ENGINE_MARKER")));
    }

    #[test]
    fn switching_away_and_back_requires_a_fresh_overview() {
        let mut s = installed_state();
        let generation = s.overview.generation;

        crate::choose_table(&mut s, "table_b".into(), false);
        let after_switch = s.overview.generation;
        assert!(after_switch > generation);
        crate::choose_table(&mut s, "table_a".into(), false);

        assert!(s.overview.generation > after_switch);
        assert!(s.overview.identity.is_none());
        assert!(s.overview.data.is_none());
        assert!(!overview_is_current(&s));
    }

    #[test]
    fn current_context_loading_still_renders_the_spinner() {
        let mut s = installed_state();
        s.overview.data = None;
        s.overview.loading = true;
        assert!(overview_is_current(&s));
        let texts = rendered_text(s);
        assert!(texts.iter().any(|text| text.contains(LOADING_TITLE)));
    }

    #[test]
    fn access_mode_badge_tone_is_warning_for_read_write() {
        let kit = app_kit(&State::default(), true);
        assert_eq!(
            crate::theme::access_mode_tone(ProfileAccessMode::ReadWrite, &kit),
            kit.c.warning.fg
        );
    }

    #[test]
    fn access_mode_badge_tone_is_neutral_for_read_only() {
        let kit = app_kit(&State::default(), true);
        let tone = crate::theme::access_mode_tone(ProfileAccessMode::ReadOnly, &kit);
        assert_eq!(tone, kit.c.info.fg);
        assert_ne!(tone, kit.c.warning.fg);
    }

    #[test]
    fn overview_context_surfaces_the_connection_access_mode() {
        let read_only = installed_state();
        let texts = rendered_text(read_only);
        assert!(texts.iter().any(|text| text == "Read-only"));

        let mut read_write = installed_state();
        read_write
            .profiles
            .push(my_dbms_ffi::ConnectionProfileRecord {
                id: "profile-a".into(),
                name: "Fixture connection".into(),
                host: "fixture.invalid".into(),
                port: 3306,
                username: "fixture".into(),
                access_mode: ProfileAccessMode::ReadWrite,
                tls_mode: my_dbms_ffi::ProfileTlsMode::Required,
                default_database: Some("tenant_a".into()),
                folder: None,
                engine: my_dbms_ffi::ProfileEngine::MySql,
                d1_account_id: None,
            });
        let texts = rendered_text(read_write);
        assert!(texts.iter().any(|text| text == "Read-write"));
    }

    #[test]
    fn scan_action_is_explicit_and_results_render_grouped_by_severity() {
        let mut s = installed_state();
        let finding = |severity, object: &str, sql: &str| my_dbms_ffi::SchemaFindingRecord {
            check_id: "redundant-index".into(),
            severity,
            object_name: object.into(),
            explanation: "Two indexes cover the same columns.".into(),
            suggested_sql: Some(sql.into()),
        };
        s.overview.scan.identity = schema_diagnostics::scan_identity(&s);
        s.overview.scan.data = Some(my_dbms_ffi::SchemaScanRecord {
            findings: vec![
                finding(
                    my_dbms_ffi::SchemaFindingSeverity::Notice,
                    "events.ix_old",
                    "ALTER TABLE `events` DROP INDEX `ix_old`;",
                ),
                finding(
                    my_dbms_ffi::SchemaFindingSeverity::Warning,
                    "orphan",
                    "ALTER TABLE `orphan` ADD PRIMARY KEY (`id`);",
                ),
            ],
            tables_examined: 2,
            rows_examined: 3,
            truncated: false,
        });
        let texts = rendered_text(s);
        assert!(texts.iter().any(|text| text.contains("Scan schema")));
        assert!(texts.iter().any(|text| text.contains("Schema diagnostics")));
        assert!(texts.iter().any(|text| text.contains("Warnings · 1")));
        assert!(texts.iter().any(|text| text.contains("Notices · 1")));
        assert!(texts
            .iter()
            .any(|text| text.contains("ALTER TABLE `events` DROP INDEX `ix_old`;")));
        assert!(texts.iter().any(|text| text.contains("Copy suggested SQL")));
    }

    #[test]
    fn scan_button_is_disabled_when_the_engine_is_unavailable() {
        fn scan_button_focusable(s: State) -> bool {
            let mut runtime =
                rune::Runtime::new(s, crate::view, (900.0, 620.0), rune::Env::new(true, 1.0));
            runtime.frame(0.0);
            runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("scan-schema-metadata"))
                .expect("the Scan schema button is mounted")
                .focusable
        }

        let without_engine = installed_state();
        assert!(without_engine.engine.is_none());
        assert!(
            !scan_button_focusable(without_engine),
            "an unavailable engine must make the button non-interactive"
        );

        let path = std::env::temp_dir().join("mydbms-overview-scan-gate.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut with_engine = installed_state();
        with_engine.engine = Some(
            my_dbms_ffi::ExplorerEngine::open(path.to_string_lossy().into_owned())
                .expect("isolated test engine"),
        );
        assert!(
            scan_button_focusable(with_engine),
            "a ready engine must leave the button enabled"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn context_change_clears_the_scan_snapshot() {
        let mut s = installed_state();
        s.overview.scan.identity = schema_diagnostics::scan_identity(&s);
        s.overview.scan.data = Some(my_dbms_ffi::SchemaScanRecord {
            findings: vec![],
            tables_examined: 1,
            rows_examined: 1,
            truncated: false,
        });
        crate::choose_table(&mut s, "table_b".into(), false);
        assert!(s.overview.scan.data.is_none());
        assert!(s.overview.scan.identity.is_none());
        assert!(!s.overview.scan.loading);
    }

    #[test]
    fn current_completion_installs_data_and_clears_loading() {
        let mut s = installed_state();
        // Simulate an in-flight request: the pane is spinning with no data,
        // but identity/generation are live for the current context.
        s.overview.data = None;
        s.overview.loading = true;
        let live_identity = overview_identity(&s).unwrap();
        let live_generation = s.overview.generation;
        assert!(overview_is_current(&s));

        let data = installed_state().overview.data.unwrap();
        complete_request(&mut s, live_identity, live_generation, Ok(data));

        assert!(s.overview.data.is_some());
        assert!(!s.overview.loading);
        assert!(s.overview.error.is_none());
        let texts = rendered_text(s);
        assert!(texts
            .iter()
            .any(|text| text.contains("STALE_ENGINE_MARKER")));
    }

    #[test]
    fn refreshing_keeps_the_loaded_overview_visible() {
        let mut s = installed_state();
        s.overview.loading = true;

        let texts = rendered_text(s);

        assert!(texts
            .iter()
            .any(|text| text.contains("Refreshing metadata…")));
        assert!(texts
            .iter()
            .any(|text| text.contains("STALE_ENGINE_MARKER")));
    }

    #[test]
    fn empty_foreign_key_section_is_reported_without_blocking() {
        let s = installed_state();

        let texts = rendered_text(s);

        assert!(texts.iter().any(|text| text == "Foreign keys"));
        assert!(texts
            .iter()
            .any(|text| text.contains("No foreign keys were reported")));
    }

    #[test]
    fn section_copy_text_keeps_every_row_and_field() {
        let mut s = installed_state();
        let mut data = s.overview.data.take().unwrap();
        data.columns.push(my_dbms_ffi::TableColumnRecord {
            name: "id".into(),
            data_type: "bigint".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: true,
        });
        data.indexes.push(my_dbms_ffi::TableIndexRecord {
            name: "PRIMARY".into(),
            columns: vec!["id".into()],
            is_unique: true,
            is_primary: true,
            index_type: "BTREE".into(),
            cardinality: Some(3),
        });

        assert_eq!(
            columns_copy_text(&data),
            "name\tdata_type\tnullable\tkey\nid\tbigint\tNO\tPRI\n"
        );
        assert_eq!(
            indexes_copy_text(&data),
            "name\tcolumns\tunique\tprimary\ttype\tcardinality\nPRIMARY\tid\tYES\tYES\tBTREE\t3\n"
        );
        assert_eq!(
            foreign_keys_copy_text(&[("customer_id".into(), "customers".into(), "id".into())]),
            "column\treferenced_table\treferenced_column\ncustomer_id\tcustomers\tid\n"
        );
    }

    #[test]
    fn completion_for_a_changed_context_never_installs_or_spins_forever() {
        let mut s = installed_state();
        s.overview.loading = true;
        let identity = overview_identity(&s).unwrap();
        let generation = s.overview.generation;
        s.table = Some("another_table".into());

        let stale_data = s.overview.data.take().unwrap();
        complete_request(&mut s, identity, generation, Ok(stale_data));

        assert!(!s.overview.loading);
        assert!(s.overview.data.is_none());
        assert!(s.overview.error.is_none());

        s.table = Some("table_a".into());
        s.overview.loading = true;
        s.overview.identity = overview_identity(&s);
        let identity = overview_identity(&s).unwrap();
        complete_request(
            &mut s,
            identity,
            generation,
            Err(my_dbms_ffi::ExplorerError::Connection),
        );
        assert_eq!(
            s.overview.error.as_deref(),
            Some("Table metadata could not be loaded. Try Refresh metadata.")
        );
        assert!(!s.overview.loading);
    }

    #[test]
    fn request_without_a_worker_or_engine_does_not_arm_a_generation() {
        let mut s = State::default();
        let generation = s.overview.generation;
        request(&mut s);
        assert_eq!(s.route, Route::Overview);
        assert_eq!(s.overview.generation, generation);
        assert!(!s.overview.loading);

        let mut s = installed_state();
        s.engine = None;
        let generation = s.overview.generation;
        request(&mut s);
        assert_eq!(s.overview.generation, generation);
        assert!(!s.overview.loading);
    }

    #[test]
    fn explicit_actions_drive_cancel_scan_and_compare() {
        let mut s = installed_state();
        s.overview.loading = true;
        cancel(&mut s);
        assert!(!s.overview.loading);
        assert!(s.overview.data.is_none());

        scan_request(&mut s);
        assert!(
            s.overview.scan.unavailable,
            "no engine is available in the fixture"
        );
        compare_request(&mut s);
        assert_eq!(s.route, Route::Overview);
    }

    #[test]
    fn populated_columns_and_indexes_render_every_value_branch() {
        let mut s = installed_state();
        let mut data = s.overview.data.take().unwrap();
        data.stats.engine = Some("InnoDB".into());
        data.stats.charset = Some("utf8mb4".into());
        data.stats.comment = Some("A table comment".into());
        data.stats.auto_increment_next = Some(101);
        data.stats.data_length = Some(2048);
        data.stats.index_length = Some(1024);
        data.columns.push(my_dbms_ffi::TableColumnRecord {
            name: "id".into(),
            data_type: "bigint".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: true,
        });
        data.columns.push(my_dbms_ffi::TableColumnRecord {
            name: "notes".into(),
            data_type: "text".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        data.indexes.push(my_dbms_ffi::TableIndexRecord {
            name: "PRIMARY".into(),
            columns: vec!["id".into()],
            is_unique: true,
            is_primary: true,
            index_type: "BTREE".into(),
            cardinality: Some(9),
        });
        data.indexes.push(my_dbms_ffi::TableIndexRecord {
            name: "ix_notes".into(),
            columns: vec!["notes".into()],
            is_unique: false,
            is_primary: false,
            index_type: "HASH".into(),
            cardinality: None,
        });
        s.overview.data = Some(data);
        let texts = rendered_text(s);
        for expected in [
            "Auto-increment next",
            "A table comment",
            "InnoDB",
            "utf8mb4",
            "AUTO",
            "PRI",
            "UNIQUE",
            "HASH",
            "No indexes were reported",
        ] {
            if expected == "No indexes were reported" {
                assert!(!texts.iter().any(|text| text.contains(expected)));
            } else {
                assert!(
                    texts.iter().any(|text| text.contains(expected)),
                    "missing {expected}"
                );
            }
        }
    }

    #[test]
    fn error_state_renders_the_redacted_retry_prompt() {
        let mut s = installed_state();
        s.overview.data = None;
        s.overview.error = Some("Table metadata could not be loaded. Try Refresh metadata.".into());
        let texts = rendered_text(s);
        assert!(texts.iter().any(|text| text.contains(ERROR_TITLE)));
        assert!(texts.iter().any(|text| text.contains("Retry")));
        assert!(!texts
            .iter()
            .any(|text| text.contains("STALE_ENGINE_MARKER")));
    }

    #[test]
    fn opaque_stats_labels_carry_plain_language_help() {
        let mut s = installed_state();
        let mut data = s.overview.data.take().unwrap();
        data.stats.avg_row_length = Some(120);
        data.stats.data_free = Some(4096);
        data.indexes.push(my_dbms_ffi::TableIndexRecord {
            name: "ix_created_at".into(),
            columns: vec!["created_at".into()],
            is_unique: false,
            is_primary: false,
            index_type: "BTREE".into(),
            cardinality: Some(42),
        });
        s.overview.data = Some(data);
        let mut runtime =
            rune::Runtime::new(s, crate::view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        let help: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.help)
            .collect();
        assert!(help.iter().any(|text| text == CARDINALITY_HELP));
        assert!(help.iter().any(|text| text == DATA_FREE_HELP));
        assert!(help.iter().any(|text| text == AVG_ROW_LENGTH_HELP));
        assert!(help.iter().any(|text| text == BTREE_HELP));
    }
}
