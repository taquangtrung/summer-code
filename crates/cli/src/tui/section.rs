//! Moving over the transcript's foldable sections from the keyboard.
//!
//! Its own module for the reason the detail pager has one: while a section is
//! selected, a handful of keys mean "move" and "fold" rather than editing the
//! prompt, which is a separate mapping from the editor's. Alt+Up enters it from
//! anywhere; any key it does not use leaves it and reaches the prompt as usual,
//! so typing never has to be preceded by a way out.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::tui::state::TuiState;

// ========================================================================
// Functions
// ========================================================================

/// Apply `key` to the section selection, reporting whether it was used.
///
/// Alt+Up and Alt+Down move the selection whether or not one is showing.
/// With a section selected, Up/Down and k/j move it, Enter, Space and Tab
/// fold or unfold it, and Esc drops it; any other key drops it too but is
/// left for the prompt, so it types as it would have.
pub(super) fn handle_section_key(state: &mut TuiState, key: &KeyEvent) -> bool {
    if key.modifiers == KeyModifiers::ALT {
        match key.code {
            KeyCode::Up => {
                state.move_section_selection(-1);
                return true;
            }
            KeyCode::Down => {
                state.move_section_selection(1);
                return true;
            }
            _ => {}
        }
    }
    if state.selected_section().is_none() {
        return false;
    }
    if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
        state.selected_section = None;
        return false;
    }
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => state.move_section_selection(-1),
        KeyCode::Down | KeyCode::Char('j') => state.move_section_selection(1),
        KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Tab => state.toggle_selected_section(),
        KeyCode::Esc => state.selected_section = None,
        _ => {
            state.selected_section = None;
            return false;
        }
    }
    true
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::state::Item;
    use crate::tui::testing::state_with;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn plain(code: KeyCode) -> KeyEvent {
        key(code, KeyModifiers::NONE)
    }

    /// A prompt, then two notices and a reply: sections at 1 and 2.
    fn transcript() -> TuiState {
        let mut state = state_with(0, &[]);
        state.transcript.push(Item::User("hi".into()));
        state.notify("first");
        state.notify("second");
        state.transcript.push(Item::Assistant("done".into()));
        state
    }

    fn collapsed(state: &TuiState, index: usize) -> bool {
        matches!(
            state.transcript[index],
            Item::Notice {
                collapsed: true,
                ..
            }
        )
    }

    #[test]
    fn alt_up_selects_the_newest_section_and_walks_older_without_leaving() {
        let mut state = transcript();
        assert!(handle_section_key(
            &mut state,
            &key(KeyCode::Up, KeyModifiers::ALT)
        ));
        assert_eq!(state.selected_section(), Some(2), "the reply does not fold");
        assert!(handle_section_key(&mut state, &plain(KeyCode::Char('k'))));
        assert_eq!(state.selected_section(), Some(1));
        assert!(handle_section_key(&mut state, &plain(KeyCode::Up)));
        assert_eq!(
            state.selected_section(),
            Some(1),
            "the oldest stays selected"
        );
    }

    #[test]
    fn moving_past_the_newest_section_gives_the_keys_back() {
        let mut state = transcript();
        handle_section_key(&mut state, &key(KeyCode::Up, KeyModifiers::ALT));
        assert!(handle_section_key(&mut state, &plain(KeyCode::Down)));
        assert_eq!(state.selected_section(), None);
        assert!(
            !handle_section_key(&mut state, &plain(KeyCode::Down)),
            "with nothing selected, Down is the prompt's history again"
        );
    }

    #[test]
    fn enter_space_and_tab_each_toggle_the_selected_section() {
        let mut state = transcript();
        handle_section_key(&mut state, &key(KeyCode::Up, KeyModifiers::ALT));
        for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Tab] {
            let before = collapsed(&state, 2);
            assert!(handle_section_key(&mut state, &plain(code)));
            assert_ne!(collapsed(&state, 2), before, "{code:?} toggles");
        }
        assert!(!collapsed(&state, 1), "only the selected section changes");
    }

    #[test]
    fn a_typed_letter_drops_the_selection_and_reaches_the_prompt() {
        let mut state = transcript();
        handle_section_key(&mut state, &key(KeyCode::Up, KeyModifiers::ALT));
        assert!(!handle_section_key(&mut state, &plain(KeyCode::Char('x'))));
        assert_eq!(state.selected_section(), None);
    }

    #[test]
    fn esc_drops_the_selection_and_is_used_up() {
        // Used up, so mid-turn it does not go on to interrupt the turn.
        let mut state = transcript();
        handle_section_key(&mut state, &key(KeyCode::Up, KeyModifiers::ALT));
        assert!(handle_section_key(&mut state, &plain(KeyCode::Esc)));
        assert_eq!(state.selected_section(), None);
    }

    #[test]
    fn a_selection_whose_section_went_away_is_no_selection() {
        let mut state = transcript();
        handle_section_key(&mut state, &key(KeyCode::Up, KeyModifiers::ALT));
        state.transcript.truncate(1);
        assert_eq!(state.selected_section(), None);
        assert!(!handle_section_key(&mut state, &plain(KeyCode::Enter)));
    }
}
