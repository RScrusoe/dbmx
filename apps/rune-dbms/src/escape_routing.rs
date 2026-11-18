//! Ordered Escape routing ported from `Sources/DBMSUI/EscapeRouting.swift`.
//!
//! Rune controls and modal/menu layers keep their native key handlers. This
//! model is for app-owned layers reached after those controls decline Escape.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    WriteConfirmation,
    ProfileEditor,
    DatabaseChooser,
    CommandPalette,
    CellInspector,
    SqlCompletion,
    GridFind,
    ScratchpadClearConfirmation,
    Scratchpad,
    RowDetail,
    TableSearch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    CancelWrite,
    DismissProfileEditor,
    DismissDatabaseChooser,
    DismissCommandPalette,
    DismissCellInspector,
    DismissSqlCompletion,
    CloseGridFind,
    CancelScratchpadClear,
    HideScratchpad,
    ClearRowDetailColumnFilter,
    CloseRowDetail,
    ClearTableSearch,
    ClearTableHighlight,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    pub alert_presented: bool,
    pub write_confirmation_presented: bool,
    pub profile_editor_presented: bool,
    pub database_chooser_presented: bool,
    pub command_palette_presented: bool,
    pub cell_inspector_presented: bool,
    pub sql_completion_presented: bool,
    pub grid_find_presented: bool,
    pub scratchpad_clear_confirmation_open: bool,
    pub scratchpad_presented: bool,
    pub row_detail_presented: bool,
    pub row_detail_column_filter: String,
    pub table_search_text: String,
    pub table_search_focused: bool,
}

impl State {
    pub fn topmost_layer(&self) -> Option<Layer> {
        [
            (Layer::WriteConfirmation, self.write_confirmation_presented),
            (Layer::ProfileEditor, self.profile_editor_presented),
            (Layer::DatabaseChooser, self.database_chooser_presented),
            (Layer::CommandPalette, self.command_palette_presented),
            (Layer::CellInspector, self.cell_inspector_presented),
            (Layer::SqlCompletion, self.sql_completion_presented),
            (Layer::GridFind, self.grid_find_presented),
            (
                Layer::ScratchpadClearConfirmation,
                self.scratchpad_clear_confirmation_open,
            ),
            (Layer::Scratchpad, self.scratchpad_presented),
            (Layer::RowDetail, self.row_detail_presented),
            (Layer::TableSearch, self.table_search_focused),
        ]
        .into_iter()
        .find_map(|(layer, presented)| presented.then_some(layer))
    }

    pub fn resolve(&self) -> Action {
        if self.alert_presented {
            return Action::None;
        }
        match self.topmost_layer() {
            Some(Layer::WriteConfirmation) => Action::CancelWrite,
            Some(Layer::ProfileEditor) => Action::DismissProfileEditor,
            Some(Layer::DatabaseChooser) => Action::DismissDatabaseChooser,
            Some(Layer::CommandPalette) => Action::DismissCommandPalette,
            Some(Layer::CellInspector) => Action::DismissCellInspector,
            Some(Layer::SqlCompletion) => Action::DismissSqlCompletion,
            Some(Layer::GridFind) => Action::CloseGridFind,
            Some(Layer::ScratchpadClearConfirmation) => Action::CancelScratchpadClear,
            Some(Layer::Scratchpad) => Action::HideScratchpad,
            Some(Layer::RowDetail) if !self.row_detail_column_filter.is_empty() => {
                Action::ClearRowDetailColumnFilter
            }
            Some(Layer::RowDetail) => Action::CloseRowDetail,
            Some(Layer::TableSearch) if !self.table_search_text.is_empty() => {
                Action::ClearTableSearch
            }
            Some(Layer::TableSearch) => Action::ClearTableHighlight,
            None => Action::None,
        }
    }
}

// why: Rune does not wire arrow keys to the Swift inspector row walk (focus
// traversal consumes Up/Down first); this is the tracked parity gap in TEST_PLAN.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowKeyOwner {
    None,
    CommandPalette,
    RowDetail,
}

// why: retained with `ArrowKeyOwner` for the tracked inspector arrow-key gap.
#[allow(dead_code)]
impl ArrowKeyOwner {
    pub fn is_panel_owner(self) -> bool {
        self == Self::RowDetail
    }

    pub fn is_palette_owner(self) -> bool {
        self == Self::CommandPalette
    }
}

// why: retained with `ArrowKeyOwner` for the tracked inspector arrow-key gap.
#[allow(dead_code)]
pub fn arrow_key_owner(state: &State) -> ArrowKeyOwner {
    if state.alert_presented || state.table_search_focused {
        return ArrowKeyOwner::None;
    }
    match state.topmost_layer() {
        Some(Layer::CommandPalette) => ArrowKeyOwner::CommandPalette,
        Some(Layer::RowDetail) => ArrowKeyOwner::RowDetail,
        _ => ArrowKeyOwner::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topmost_layer_wins_and_only_one_action_is_selected() {
        let state = State {
            profile_editor_presented: true,
            command_palette_presented: true,
            cell_inspector_presented: true,
            scratchpad_presented: true,
            ..State::default()
        };
        assert_eq!(state.topmost_layer(), Some(Layer::ProfileEditor));
        assert_eq!(state.resolve(), Action::DismissProfileEditor);
    }

    #[test]
    fn alerts_own_escape_even_when_app_layers_are_present() {
        let state = State {
            alert_presented: true,
            command_palette_presented: true,
            ..State::default()
        };
        assert_eq!(state.resolve(), Action::None);
    }

    #[test]
    fn row_detail_and_focused_search_keep_their_two_stage_rules() {
        let row_detail = State {
            row_detail_presented: true,
            row_detail_column_filter: "id".into(),
            ..State::default()
        };
        assert_eq!(row_detail.resolve(), Action::ClearRowDetailColumnFilter);
        let empty_search = State {
            table_search_focused: true,
            ..State::default()
        };
        assert_eq!(empty_search.resolve(), Action::ClearTableHighlight);
        let typed_search = State {
            table_search_focused: true,
            table_search_text: "orders".into(),
            ..State::default()
        };
        assert_eq!(typed_search.resolve(), Action::ClearTableSearch);
    }

    #[test]
    fn scratchpad_clear_confirmation_owns_escape_before_the_panel() {
        let state = State {
            scratchpad_presented: true,
            scratchpad_clear_confirmation_open: true,
            row_detail_presented: true,
            ..State::default()
        };
        assert_eq!(
            state.topmost_layer(),
            Some(Layer::ScratchpadClearConfirmation)
        );
        assert_eq!(state.resolve(), Action::CancelScratchpadClear);
        let without_confirmation = State {
            scratchpad_presented: true,
            ..State::default()
        };
        assert_eq!(
            without_confirmation.topmost_layer(),
            Some(Layer::Scratchpad)
        );
        assert_eq!(without_confirmation.resolve(), Action::HideScratchpad);
    }

    #[test]
    fn arrow_ownership_respects_alerts_text_focus_and_layer_order() {
        let palette = State {
            command_palette_presented: true,
            row_detail_presented: true,
            ..State::default()
        };
        assert_eq!(arrow_key_owner(&palette), ArrowKeyOwner::CommandPalette);
        assert!(arrow_key_owner(&palette).is_palette_owner());
        let focused_search = State {
            table_search_focused: true,
            row_detail_presented: true,
            ..State::default()
        };
        assert_eq!(arrow_key_owner(&focused_search), ArrowKeyOwner::None);
        let panel = State {
            row_detail_presented: true,
            ..State::default()
        };
        assert_eq!(arrow_key_owner(&panel), ArrowKeyOwner::RowDetail);
        assert!(arrow_key_owner(&panel).is_panel_owner());
    }
}
