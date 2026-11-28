use provider::PROFILES;

use super::*;
use crate::tui::slash::COMMANDS;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn modified(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn type_str(editor: &mut InputEditor, text: &str) {
    for ch in text.chars() {
        editor.handle(key(KeyCode::Char(ch)));
    }
}

#[test]
fn typing_and_submitting_yields_the_line() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello");
    assert_eq!(editor.buffer(), "hello");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    assert_eq!(editor.take(), "hello");
    assert!(editor.buffer().is_empty());
}

#[test]
fn backspace_and_cursor_movement_edit_in_place() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "abc");
    editor.handle(key(KeyCode::Left));
    editor.handle(key(KeyCode::Backspace));
    assert_eq!(editor.buffer(), "ac");
    editor.handle(key(KeyCode::End));
    editor.handle(key(KeyCode::Backspace));
    assert_eq!(editor.buffer(), "a");
}

#[test]
fn inserting_in_the_middle_shifts_the_tail() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "ac");
    editor.handle(key(KeyCode::Home));
    editor.handle(key(KeyCode::Right));
    editor.handle(key(KeyCode::Char('b')));
    assert_eq!(editor.buffer(), "abc");
}

#[test]
fn an_empty_submit_is_a_noop() {
    let mut editor = InputEditor::new();
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Edited);
}

#[test]
fn ctrl_d_exits_and_ctrl_c_exits_on_a_second_press() {
    // One reflexive Ctrl-C used to end the session; it now asks first.
    let mut editor = InputEditor::new();
    assert_eq!(editor.handle(ctrl('d')), InputAction::Exit);
    assert_eq!(editor.handle(ctrl('c')), InputAction::ConfirmExit);
    assert_eq!(editor.handle(ctrl('c')), InputAction::Exit);
}

#[test]
fn ctrl_c_clears_the_line_but_ctrl_y_brings_it_back() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "a long carefully written prompt");
    assert_eq!(editor.handle(ctrl('c')), InputAction::Edited);
    assert_eq!(editor.buffer(), "");
    editor.handle(ctrl('y'));
    assert_eq!(editor.buffer(), "a long carefully written prompt");
}

#[test]
fn browsing_history_keeps_the_draft_being_written() {
    // One Up used to overwrite the draft with no way back.
    let mut editor = InputEditor::new();
    type_str(&mut editor, "sent earlier");
    editor.take();
    type_str(&mut editor, "half-written");
    editor.handle(key(KeyCode::Up));
    assert_eq!(editor.buffer(), "sent earlier");
    editor.handle(key(KeyCode::Down));
    assert_eq!(editor.buffer(), "half-written");
}

#[test]
fn the_cursor_column_tracks_characters_not_bytes() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "é"); // two bytes, one char
    assert_eq!(editor.cursor_column(), 1);
}

fn searchable() -> InputEditor {
    InputEditor::new().with_history(vec![
        "fix the Parser bug".into(),
        "run the tests".into(),
        "fix the lexer".into(),
    ])
}

#[test]
fn ctrl_r_finds_the_newest_match_and_steps_to_older_ones() {
    let mut editor = searchable();
    editor.handle(ctrl('r'));
    type_str(&mut editor, "fix");
    assert_eq!(editor.buffer(), "fix the lexer", "the newest match first");
    editor.handle(ctrl('r'));
    assert_eq!(
        editor.buffer(),
        "fix the Parser bug",
        "again: the next older"
    );
    editor.handle(ctrl('r'));
    assert_eq!(
        editor.buffer(),
        "fix the Parser bug",
        "no older match stays put"
    );
    assert_eq!(
        editor.search_label().as_deref(),
        Some("(reverse-i-search)`fix'")
    );
}

#[test]
fn ctrl_r_narrows_case_blind_and_reports_a_failing_query() {
    let mut editor = searchable();
    editor.handle(ctrl('r'));
    type_str(&mut editor, "PARSER");
    assert_eq!(editor.buffer(), "fix the Parser bug");
    type_str(&mut editor, "x");
    assert_eq!(
        editor.buffer(),
        "fix the Parser bug",
        "the last match stays"
    );
    assert_eq!(
        editor.search_label().as_deref(),
        Some("(failing reverse-i-search)`PARSERx'")
    );
    editor.handle(key(KeyCode::Backspace));
    assert_eq!(
        editor.search_label().as_deref(),
        Some("(reverse-i-search)`PARSER'")
    );
}

#[test]
fn enter_accepts_a_search_match_without_sending_it() {
    // Sending an old prompt on the Enter that picked it starts a turn the
    // user has not reread.
    let mut editor = searchable();
    editor.handle(ctrl('r'));
    type_str(&mut editor, "tests");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Edited);
    assert!(!editor.is_searching());
    assert_eq!(editor.buffer(), "run the tests");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
}

#[test]
fn esc_cancels_a_search_and_restores_the_draft() {
    let mut editor = searchable();
    type_str(&mut editor, "half a thought");
    editor.handle(key(KeyCode::Left));
    editor.handle(ctrl('r'));
    type_str(&mut editor, "lexer");
    assert_eq!(editor.buffer(), "fix the lexer");
    editor.handle(key(KeyCode::Esc));
    assert!(!editor.is_searching());
    assert_eq!(editor.buffer(), "half a thought");
    assert_eq!(editor.cursor(), "half a though".len(), "the cursor too");
}

#[test]
fn an_editing_key_accepts_the_match_and_then_edits_it() {
    let mut editor = searchable();
    editor.handle(ctrl('r'));
    type_str(&mut editor, "run");
    editor.handle(ctrl('a'));
    assert!(!editor.is_searching());
    type_str(&mut editor, "now ");
    assert_eq!(editor.buffer(), "now run the tests");
}

#[test]
fn the_wheel_moves_within_the_draft_but_never_recalls_history_over_it() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "earlier");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    editor.take();
    type_str(&mut editor, "draft");
    assert!(!editor.wheel(true), "one line: nothing to move");
    assert_eq!(editor.buffer(), "draft", "the draft survives the notch");

    editor.insert_str("\nsecond line");
    assert!(editor.wheel(true), "a line above to move to");
    assert_eq!(editor.buffer(), "draft\nsecond line");
}

#[test]
fn up_down_recalls_history_and_returns_to_a_fresh_line() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "first");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    assert_eq!(editor.take(), "first");
    type_str(&mut editor, "second");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    assert_eq!(editor.take(), "second");

    // Up recalls the most recent (second), then the older (first).
    editor.handle(key(KeyCode::Up));
    assert_eq!(editor.buffer(), "second");
    editor.handle(key(KeyCode::Up));
    assert_eq!(editor.buffer(), "first");
    // A third Up stays at the oldest.
    editor.handle(key(KeyCode::Up));
    assert_eq!(editor.buffer(), "first");
    // Down walks back to second, then to a fresh empty line.
    editor.handle(key(KeyCode::Down));
    assert_eq!(editor.buffer(), "second");
    editor.handle(key(KeyCode::Down));
    assert!(
        editor.buffer().is_empty(),
        "past the newest is a fresh line"
    );
}

#[test]
fn consecutive_duplicate_submissions_dedup_in_history() {
    let mut editor = InputEditor::new();
    for _ in 0..2 {
        type_str(&mut editor, "same");
        editor.handle(key(KeyCode::Enter));
        editor.take();
    }
    editor.handle(key(KeyCode::Up));
    editor.handle(key(KeyCode::Up));
    // Only one "same" in history, so a second Up stays put.
    assert_eq!(editor.buffer(), "same");
}

#[test]
fn every_newline_key_inserts_rather_than_submits() {
    // Three ways in because no one of them works everywhere: Shift-Enter
    // only arrives where the terminal reports the modifier, and a terminal
    // that reports neither Alt nor Shift on Enter leaves the backslash as
    // the only route. Each is asserted because each covers a terminal the
    // others do not.
    for key in [
        modified(KeyCode::Enter, KeyModifiers::ALT),
        modified(KeyCode::Enter, KeyModifiers::SHIFT),
        ctrl('j'),
    ] {
        let mut editor = InputEditor::new();
        type_str(&mut editor, "first");
        assert_eq!(editor.handle(key), InputAction::Edited, "{key:?} submitted");
        type_str(&mut editor, "second");
        assert_eq!(editor.buffer(), "first\nsecond", "{key:?}");
    }
}

#[test]
fn a_trailing_backslash_continues_the_line() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "first\\");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Edited);
    type_str(&mut editor, "second");
    assert_eq!(
        editor.buffer(),
        "first\nsecond",
        "the backslash is consumed, not sent to the model"
    );
    // A plain Enter on a line that does not end in one still submits.
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
}

#[test]
fn a_pasted_block_arrives_as_one_line_with_its_newlines() {
    // The bug this closes: without bracketed paste the same text arrived as
    // keystrokes, and each embedded Enter submitted, so pasting a five-line
    // stack trace started five turns against the model.
    let mut editor = InputEditor::new();
    editor.insert_str("line one\nline two\nline three");
    assert_eq!(editor.cursor_row(), 2);
    assert_eq!(editor.buffer().split('\n').count(), 3);
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    assert_eq!(editor.take(), "line one\nline two\nline three");
}

#[test]
fn pasted_crlf_and_cr_are_normalized_to_maintain_newlines() {
    let mut editor = InputEditor::new();
    editor.insert_str("first\r\nsecond\rthird\nfourth");
    assert_eq!(editor.buffer(), "first\nsecond\nthird\nfourth");
    assert_eq!(editor.cursor_row(), 3);
    assert_eq!(editor.take(), "first\nsecond\nthird\nfourth");
}

#[test]
fn ctrl_k_on_multiline_buffer_kills_only_to_line_end() {
    let mut editor = InputEditor::new();
    editor.insert_str("first line\nsecond line\nthird line");
    // Move to start of line 2
    editor.handle(key(KeyCode::Up));
    editor.handle(ctrl('a'));
    assert_eq!(editor.cursor_row(), 1);
    assert_eq!(editor.cursor_column(), 0);

    // Kill line 2 content
    editor.handle(ctrl('k'));
    assert_eq!(editor.buffer(), "first line\n\nthird line");

    // Kill the newline itself
    editor.handle(ctrl('k'));
    assert_eq!(editor.buffer(), "first line\nthird line");
}

#[test]
fn up_and_down_move_between_lines_and_keep_the_column() {
    let mut editor = InputEditor::new();
    editor.insert_str("abcdef\nxy\nghijkl");
    // Cursor at the end of line 3, column 6. Up lands on line 2, which is
    // only two columns wide, so it clamps to the end of that line.
    editor.handle(key(KeyCode::Up));
    assert_eq!((editor.cursor_row(), editor.cursor_column()), (1, 2));
    // And there it stays: there is no sticky goal column, so a second Up
    // carries column 2 rather than restoring the 6 it started from. Worth
    // pinning, because it is the behaviour someone would otherwise "fix"
    // into a regression while chasing the editor feel.
    editor.handle(key(KeyCode::Up));
    assert_eq!((editor.cursor_row(), editor.cursor_column()), (0, 2));
    editor.handle(key(KeyCode::Down));
    assert_eq!(editor.cursor_row(), 1);
}

#[test]
fn a_multi_line_buffer_never_loses_itself_to_history() {
    // Up at the top line of a half-composed message must not recall
    // history over it: there is no undo, and the message is gone.
    let mut editor = InputEditor::new();
    type_str(&mut editor, "an old line");
    editor.handle(key(KeyCode::Enter));
    editor.take();

    editor.insert_str("draft line one\ndraft line two");
    editor.handle(key(KeyCode::Up));
    editor.handle(key(KeyCode::Up));
    assert_eq!(
        editor.buffer(),
        "draft line one\ndraft line two",
        "history overwrote a draft"
    );
}

#[test]
fn home_and_end_are_scoped_to_the_cursors_own_line() {
    let mut editor = InputEditor::new();
    editor.insert_str("first\nsecond");
    editor.handle(key(KeyCode::Home));
    assert_eq!((editor.cursor_row(), editor.cursor_column()), (1, 0));
    editor.handle(key(KeyCode::End));
    assert_eq!((editor.cursor_row(), editor.cursor_column()), (1, 6));
}

#[test]
fn a_buffer_ending_in_a_newline_puts_the_cursor_on_a_new_row() {
    // The view sizes the input box from the buffer's `split('\n')` count and
    // places the caret at `cursor_row`. The two have to agree, and
    // `str::lines` would drop the trailing empty line, drawing the caret a
    // row above where the next character lands.
    let mut editor = InputEditor::new();
    editor.insert_str("one\n");
    assert_eq!(editor.buffer().split('\n').count(), 2);
    assert_eq!(editor.cursor_row(), 1);
    assert_eq!(editor.cursor_column(), 0);
}

#[test]
fn page_keys_ask_the_driver_to_scroll() {
    let mut editor = InputEditor::new();
    assert_eq!(editor.handle(key(KeyCode::PageUp)), InputAction::ScrollUp);
    assert_eq!(
        editor.handle(key(KeyCode::PageDown)),
        InputAction::ScrollDown
    );
}

#[test]
fn a_slash_opens_the_menu_and_tab_completes_the_selection() {
    let mut editor = InputEditor::new();
    editor.handle(key(KeyCode::Char('/')));
    let menu = editor.completion().expect("menu opens on a bare slash");
    assert_eq!(menu.matches.len(), COMMANDS.len());
    assert_eq!(menu.selected, 0);
    // Down moves the selection, not history: the buffer is unchanged.
    editor.handle(key(KeyCode::Down));
    assert_eq!(editor.completion().unwrap().selected, 1);
    assert_eq!(editor.buffer(), "/");
    // Tab fills the highlighted command (index 1 in COMMANDS is `status`).
    editor.handle(key(KeyCode::Tab));
    assert_eq!(editor.buffer(), "/status");
}

#[test]
fn a_bare_question_mark_shows_keybindings_instead_of_typing() {
    // Claude Code's convention: a lone `?` on an empty line is the
    // keybindings shortcut, not the start of a message or a command-menu
    // filter, so it is consumed rather than inserted.
    let mut editor = InputEditor::new();
    assert_eq!(
        editor.handle(key(KeyCode::Char('?'))),
        InputAction::ShowKeybindings
    );
    assert!(
        editor.buffer().is_empty(),
        "the `?` was consumed, not typed"
    );
    assert!(editor.completion().is_none(), "no menu opens");
}

#[test]
fn esc_dismisses_the_menu_without_touching_the_buffer() {
    let mut editor = InputEditor::new();
    editor.handle(key(KeyCode::Char('/')));
    assert!(editor.completion().is_some(), "menu opens on a bare slash");
    assert_eq!(editor.handle(key(KeyCode::Esc)), InputAction::Edited);
    assert!(
        editor.completion().is_none(),
        "Esc closes the menu the buffer would otherwise still show"
    );
    assert_eq!(editor.buffer(), "/", "Esc does not touch what was typed");
}

#[test]
fn typing_after_a_dismissal_can_reopen_the_menu() {
    let mut editor = InputEditor::new();
    editor.handle(key(KeyCode::Char('/')));
    editor.handle(key(KeyCode::Esc));
    assert!(editor.completion().is_none());
    editor.handle(key(KeyCode::Char('h')));
    assert!(
        editor.completion().is_some(),
        "a further edit un-dismisses the menu"
    );
}

#[test]
fn entering_login_from_the_command_menu_opens_the_provider_menu_instead_of_submitting() {
    // The exact sequence the review named: typing `/login` and pressing
    // Enter (not Tab) used to submit the bare command immediately, since
    // Enter on an open menu both fills and submits -- landing on the
    // "usage: /login <provider> <token>" error before the provider menu
    // was ever seen.
    let mut editor = InputEditor::new();
    for ch in "/login".chars() {
        editor.handle(key(KeyCode::Char(ch)));
    }
    assert_eq!(
        editor.handle(key(KeyCode::Enter)),
        InputAction::Edited,
        "an incomplete `/login` must not submit"
    );
    assert_eq!(editor.buffer(), "/login ");
    let menu = editor
        .completion()
        .expect("the provider menu opens right after Enter");
    assert_eq!(menu.kind, CompletionKind::LoginProvider);
}

#[test]
fn entering_a_provider_from_its_menu_submits_the_login_line() {
    // Accepting a provider row is a complete line now: `/login
    // <provider>` with no token opens the masked key entry downstream,
    // so Enter submits it instead of sitting open waiting for a
    // clear-text token that would land in recallable history.
    let mut editor = InputEditor::new();
    for ch in "/login anth".chars() {
        editor.handle(key(KeyCode::Char(ch)));
    }
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    assert_eq!(editor.take(), "/login anthropic");
}

#[test]
fn login_provider_menu_lists_every_provider_before_any_letter_is_typed() {
    let mut editor = InputEditor::new();
    for ch in "/login ".chars() {
        editor.handle(key(KeyCode::Char(ch)));
    }
    let menu = editor
        .completion()
        .expect("the trailing space alone should open the provider menu");
    assert_eq!(menu.kind, CompletionKind::LoginProvider);
    let names: Vec<&str> = menu.matches.iter().map(|row| row.name.as_ref()).collect();
    let expected: Vec<&str> = PROFILES.iter().map(|profile| profile.id.as_str()).collect();
    assert_eq!(names, expected);
}

#[test]
fn login_provider_argument_completes_from_the_registry() {
    let mut editor = InputEditor::new();
    for ch in "/login anth".chars() {
        editor.handle(key(KeyCode::Char(ch)));
    }
    let menu = editor.completion().expect("anth matches anthropic");
    assert_eq!(menu.kind, CompletionKind::LoginProvider);
    assert_eq!(menu.matches.len(), 1);
    assert_eq!(menu.matches[0].name, "anthropic");
    editor.handle(key(KeyCode::Tab));
    assert_eq!(editor.buffer(), "/login anthropic");
    // A second space starts the token argument, closing the provider menu.
    editor.handle(key(KeyCode::Char(' ')));
    assert!(
        editor.completion().is_none(),
        "the provider menu only owns the first argument"
    );
}

#[test]
fn enter_on_an_open_menu_runs_the_selected_command() {
    let mut editor = InputEditor::new();
    editor.handle(key(KeyCode::Char('/')));
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Submit);
    assert_eq!(editor.take(), "/help");
}

#[test]
fn the_menu_intercepts_up_down_instead_of_history() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "first");
    editor.handle(key(KeyCode::Enter));
    editor.take();
    type_str(&mut editor, "/");
    // With the menu open, Up moves the selection, not history.
    editor.handle(key(KeyCode::Up));
    assert_eq!(editor.buffer(), "/", "history was not recalled");
    assert_eq!(editor.completion().unwrap().selected, COMMANDS.len() - 1);
}

#[test]
fn ctrl_n_and_p_navigate_the_command_menu() {
    let mut editor = InputEditor::new();
    editor.handle(key(KeyCode::Char('/')));
    assert_eq!(editor.completion().unwrap().selected, 0);
    // Ctrl-N moves down the menu (like Down); the buffer is unchanged.
    editor.handle(ctrl('n'));
    assert_eq!(editor.completion().unwrap().selected, 1);
    assert_eq!(editor.buffer(), "/");
    // Ctrl-P moves back up (like Up).
    editor.handle(ctrl('p'));
    assert_eq!(editor.completion().unwrap().selected, 0);
}

#[test]
fn ctrl_n_and_p_recall_history_when_no_menu() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "first");
    editor.handle(key(KeyCode::Enter));
    editor.take();
    // No slash menu: Ctrl-P recalls the most recent submission.
    editor.handle(ctrl('p'));
    assert_eq!(editor.buffer(), "first");
    // Ctrl-N returns to a fresh empty line.
    editor.handle(ctrl('n'));
    assert!(editor.buffer().is_empty());
}

#[test]
fn emacs_chords_move_edit_kill_and_yank() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello");
    // Ctrl-A / Ctrl-E move to the line start / end.
    editor.handle(ctrl('a'));
    assert_eq!(editor.cursor_column(), 0);
    editor.handle(ctrl('e'));
    // Ctrl-U kills from the cursor back to the line start; Ctrl-Y yanks it.
    editor.handle(ctrl('u'));
    assert_eq!(editor.buffer(), "");
    editor.handle(ctrl('y'));
    assert_eq!(editor.buffer(), "hello");
    // Ctrl-K kills to the end.
    editor.handle(ctrl('a'));
    editor.handle(ctrl('k'));
    assert_eq!(editor.buffer(), "");
}

#[test]
fn ctrl_w_kills_the_word_before_the_cursor() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "foo bar baz");
    editor.handle(ctrl('w'));
    assert_eq!(editor.buffer(), "foo bar ");
    editor.handle(ctrl('w'));
    assert_eq!(editor.buffer(), "foo ");
    // The killed word is on the kill ring for Ctrl-Y.
    editor.handle(ctrl('y'));
    assert_eq!(editor.buffer(), "foo bar ");
}

#[test]
fn ctrl_t_transposes_the_two_chars_before_the_cursor() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "ab");
    editor.handle(ctrl('t'));
    assert_eq!(editor.buffer(), "ba");
}

#[test]
fn ctrl_b_and_ctrl_f_move_the_caret_one_char() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "abc");
    editor.handle(ctrl('b'));
    assert_eq!(editor.cursor_column(), 2);
    editor.handle(ctrl('a'));
    editor.handle(ctrl('f'));
    assert_eq!(editor.cursor_column(), 1);
}

#[test]
fn ctrl_d_deletes_forward_and_ctrl_h_backspaces() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "abc");
    editor.handle(ctrl('a'));
    assert_eq!(editor.handle(ctrl('d')), InputAction::Edited);
    assert_eq!(editor.buffer(), "bc");
    editor.handle(ctrl('e'));
    editor.handle(ctrl('h'));
    assert_eq!(editor.buffer(), "b");
}

#[test]
fn custom_keybinding_overrides_default_behavior() {
    let mut keymap = crate::keybindings::Keymap::new();
    keymap.bind(
        KeyModifiers::CONTROL,
        KeyCode::Char('h'),
        crate::keybindings::KeyAction::CursorLineStart,
    );

    let mut editor = InputEditor::new().with_keymap(keymap);
    type_str(&mut editor, "hello");
    editor.handle(ctrl('h'));
    assert_eq!(editor.cursor_column(), 0);
}

#[test]
fn default_edit_mode_is_emacs() {
    let editor = InputEditor::new();
    assert_eq!(editor.edit_mode(), EditMode::Emacs);
}

#[test]
fn vim_mode_normal_and_insert_transitions() {
    let mut editor = InputEditor::new().with_edit_mode(EditMode::VimNormal);
    assert_eq!(editor.edit_mode(), EditMode::VimNormal);

    // 'i' transitions to Insert mode
    editor.handle(key(KeyCode::Char('i')));
    assert_eq!(editor.edit_mode(), EditMode::VimInsert);

    // Typing inserts text in Insert mode
    type_str(&mut editor, "hello world");
    assert_eq!(editor.buffer(), "hello world");

    // Esc transitions back to Normal mode
    editor.handle(key(KeyCode::Esc));
    assert_eq!(editor.edit_mode(), EditMode::VimNormal);

    // Normal mode motions: '0' jumps to line start, '$' jumps to end
    editor.handle(key(KeyCode::Char('0')));
    assert_eq!(editor.cursor_column(), 0);
    editor.handle(key(KeyCode::Char('$')));
    assert_eq!(editor.cursor_column(), 11);

    // 'b' jumps back one word, 'w' jumps forward
    editor.handle(key(KeyCode::Char('b')));
    assert_eq!(editor.cursor_column(), 6); // start of "world"
    editor.handle(key(KeyCode::Char('w')));
    assert_eq!(editor.cursor_column(), 11);

    // 'x' deletes char under cursor
    editor.handle(key(KeyCode::Char('0')));
    editor.handle(key(KeyCode::Char('x')));
    assert_eq!(editor.buffer(), "ello world");

    // 'dw' deletes word forward
    editor.handle(key(KeyCode::Char('d')));
    editor.handle(key(KeyCode::Char('w')));
    assert_eq!(editor.buffer(), "world");

    // 'dd' deletes line
    editor.handle(key(KeyCode::Char('d')));
    editor.handle(key(KeyCode::Char('d')));
    assert_eq!(editor.buffer(), "");

    // 'p' pastes last kill
    editor.handle(key(KeyCode::Char('p')));
    assert_eq!(editor.buffer(), "world");
}

#[test]
fn emacs_mode_word_motions_and_deletions() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello world test");
    assert_eq!(editor.cursor_column(), 16);

    // Alt-B moves backward one word
    editor.handle(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
    assert_eq!(editor.cursor_column(), 12); // start of "test"

    editor.handle(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
    assert_eq!(editor.cursor_column(), 6); // start of "world"

    // Alt-F moves forward one word
    editor.handle(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
    assert_eq!(editor.cursor_column(), 11); // end of "world"

    editor.handle(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(editor.cursor_column(), 16); // end of "test"

    // Alt-Backspace / Ctrl-Backspace kills word backward
    editor.handle(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(editor.buffer(), "hello world ");

    // Alt-D kills word forward
    editor.handle(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)); // start of line
    assert_eq!(editor.cursor_column(), 0);
    editor.handle(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
    assert_eq!(editor.buffer(), " world ");

    // Ctrl-Y yanks back last kill ("hello")
    editor.handle(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert_eq!(editor.buffer(), "hello world ");
}

#[test]
fn emacs_mode_case_modifications_and_transposition() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello world");
    editor.handle(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)); // cursor at 0

    // Alt-U uppercases word forward
    editor.handle(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT));
    assert_eq!(editor.buffer(), "HELLO world");
    assert_eq!(editor.cursor_column(), 5);

    // Alt-L lowercases word forward
    editor.handle(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    editor.handle(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT));
    assert_eq!(editor.buffer(), "hello world");

    // Alt-C capitalizes word forward
    editor.handle(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    editor.handle(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
    assert_eq!(editor.buffer(), "Hello world");

    // Alt-T transposes words
    editor.handle(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)); // cursor at end
    editor.handle(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    assert_eq!(editor.buffer(), "world Hello");

    // Ctrl-T transposes characters
    editor.handle(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    assert_eq!(editor.buffer(), "world Helol");
}

#[test]
fn shift_tab_switches_mode() {
    let mut editor = InputEditor::new();
    let action = editor.handle(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(action, InputAction::SwitchMode);

    let action2 = editor.handle(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
    assert_eq!(action2, InputAction::SwitchMode);
}

#[test]
fn a_partial_command_never_runs_one_that_discards_work() {
    // Completing a command that reverts files is fine; running it needs a
    // second Enter.
    let mut editor = InputEditor::new();
    type_str(&mut editor, "/rew");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Edited);
    assert_eq!(editor.buffer(), "/rewind");
}

#[test]
fn enter_in_the_file_menu_completes_the_path_without_sending() {
    // Completion walks the working directory, which under `cargo test` is
    // this crate's root.
    let mut editor = InputEditor::new();
    type_str(&mut editor, "see @Cargo.to");
    assert_eq!(editor.handle(key(KeyCode::Enter)), InputAction::Edited);
    assert!(
        editor.buffer().contains("Cargo.toml"),
        "{}",
        editor.buffer()
    );
}
