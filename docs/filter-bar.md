# Filter bar: required behaviour

Binding requirements for the browse-table filter bar. Any change that touches
filter UI must keep every item here and keep its tests passing. Product scope
lives in `FEATURES.html`; this file records the interaction contract.

## Surface

1. On a table surface the filter editor is always mounted. A fresh table load,
   Apply, Clear, or row navigation never collapses it into a "+ Filter" chip
   bar, and there is no extra button to reveal the filters. The chip bar stays
   available only to hosts that explicitly choose a collapsed presentation.
2. On a fresh table load the caret is in the selected row's value field.
3. Enter in the value field applies the draft through the same path as the
   Apply button. Apply keeps the editor mounted.

## Keyboard

4. `Ctrl+Shift+Tab` walks the filter row backwards: value -> operator ->
   column -> value.
   Plain `Shift+Tab` is ordinary reverse traversal: value -> operator ->
   column -> checkbox.
5. The column and operator pickers behave like searchable combo boxes while
   closed:
   - printable characters extend a type-ahead prefix and select the first
     option whose label starts with it (case-insensitive);
   - `Up` / `Down` cycle to the previous / next option, wrapping, and reset the
     prefix;
   - `Backspace` shortens the prefix and `Escape` clears it;
   - `Enter` opens the full list.
6. Type-ahead in a picker never inserts text into the value field.
7. `Cmd+Shift+F` jumps into the first filter row's value field from anywhere
   on the table, skipping disabled rows and rows whose operator takes no value.
   It selects that row so later Tab traversal continues from it.

## Retention

8. Filter state is remembered per `profile / database / table`: leaving a
   table and returning restores its applied filters and uncommitted drafts,
   with the editor expanded and the applied filters still in effect.
9. The durable browse preference stores a table's filters and sort together,
   so reopening the app restores them. An in-memory per-tab value always wins
   over the durable record.

## Layout

10. Column and operator pickers are filled, rounded controls with the chevron
    beside their label, sized to their content. They must not look like plain
    text inputs or like each other.
11. The value field takes the remaining width and keeps its readable minimum.

## Tests

- Unit (`filter_editor.rs`): type-ahead matching, cycling, draft mapping, and
  first-value focus.
- Runtime (`filter_editor_view.rs`): focus chord, Enter apply, always-mounted
  editor, picker sizing, and row-walk scroll retention.
- End-to-end (`e2e_flows_*.rs`, `main.rs`): apply / remove / clear, per-table
  restore, the first-value shortcut, and durable preference load and save
  guards.
