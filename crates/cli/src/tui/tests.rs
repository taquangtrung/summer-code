use std::time::{Duration, Instant};

use tokio::sync::mpsc::unbounded_channel;
use tokio::time::timeout;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{starts_a_fresh_command, status_text, statusline_output};
use crate::tui::testing::state_with;

use crate::tui::TuiState;
use crate::tui::state::PromptDisplay;
use sandbox::Grant;

#[test]
fn status_text_shows_the_session_card() {
    let mut state = state_with(600, &[]);
    state.session_id = "abc123".into();
    state.sessions_dir = "/home/u/.summer/projects/-repo-x/sessions".into();
    state.provider = "anthropic".into();
    let text = status_text(&state);
    assert!(text.contains("model: mock"), "{text}");
    assert!(text.contains("provider: anthropic"), "{text}");
    assert!(
        text.contains("session: untitled session (abc123)"),
        "{text}"
    );
    assert!(
        text.contains("session file: /home/u/.summer/projects/-repo-x/sessions/abc123.jsonl"),
        "{text}"
    );
}

#[test]
fn starts_a_fresh_command_only_on_a_bare_leading_slash_or_question_mark() {
    let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
    assert!(
        starts_a_fresh_command(&slash, ""),
        "a `/` on an empty buffer starts a command"
    );
    assert!(
        !starts_a_fresh_command(&slash, "src"),
        "a `/` continuing a path (src/main.rs) is not a fresh command"
    );
    let question = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE);
    assert!(
        starts_a_fresh_command(&question, ""),
        "a `?` on an empty buffer starts a command"
    );
    assert!(
        !starts_a_fresh_command(&question, "what is this"),
        "a `?` ending a sentence is not a fresh command"
    );
    let other = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    assert!(
        !starts_a_fresh_command(&other, ""),
        "only `/` or `?` counts, not any key on an empty buffer"
    );
}

#[tokio::test]
async fn statusline_output_never_resolves_once_the_sender_is_dropped() {
    // The bug this closes: a `biased` select listing this branch first
    // starved every branch after it (most critically the keyboard event
    // stream) whenever no command statusline was configured, because a
    // dropped sender used to make `recv` resolve to `None` on every poll
    // instead of pending.
    let (tx, mut rx) = unbounded_channel::<String>();
    tx.send("cwd: /repo".to_string()).expect("receiver open");
    assert_eq!(statusline_output(&mut rx).await, "cwd: /repo");

    drop(tx);
    let closed = timeout(Duration::from_millis(20), statusline_output(&mut rx)).await;
    assert!(closed.is_err(), "a dropped sender must never resolve");
}

#[test]
fn resolve_prompt_bullet_navigation_and_enter() {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut pending = Some(super::PendingPrompt {
        rule: None,
        reply: tx,
    });
    let mut state = state_with(0, &[]);
    state.pending_prompt = Some(PromptDisplay {
        armed_at: Instant::now(),
        description: "test".into(),
        diff: None,
        offer: Some("rule".into()),
        selected: 0,
    });

    // Down arrow moves selected from 0 to 1
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    assert!(super::resolve_prompt(&mut pending, &mut state, &down));
    assert_eq!(state.pending_prompt.as_ref().unwrap().selected, 1);
    assert!(pending.is_some());

    // Ctrl-N moves selected from 1 to 2
    let ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert!(super::resolve_prompt(&mut pending, &mut state, &ctrl_n));
    assert_eq!(state.pending_prompt.as_ref().unwrap().selected, 2);
    assert!(pending.is_some());

    // Ctrl-P moves selected from 2 back to 1
    let ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(super::resolve_prompt(&mut pending, &mut state, &ctrl_p));
    assert_eq!(state.pending_prompt.as_ref().unwrap().selected, 1);
    assert!(pending.is_some());

    // Enter submits the selected choice (1 -> AllowRule)
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(super::resolve_prompt(&mut pending, &mut state, &enter));
    assert!(pending.is_none());
    assert!(state.pending_prompt.is_none());
    let grant = rx.try_recv().unwrap();
    assert!(grant.allow);
}

fn open_prompt(
    armed_at: Instant,
) -> (
    Option<super::PendingPrompt>,
    TuiState,
    tokio::sync::oneshot::Receiver<Grant>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let pending = Some(super::PendingPrompt {
        rule: None,
        reply: tx,
    });
    let mut state = state_with(0, &[]);
    state.pending_prompt = Some(PromptDisplay {
        armed_at,
        description: "run rm -rf build".into(),
        diff: None,
        offer: Some("rule".into()),
        selected: 0,
    });
    (pending, state, rx)
}

#[test]
fn a_prompt_ignores_keys_until_it_could_have_been_read() {
    // Enter pressed to send the next message, landing just as the prompt
    // appeared, granted "Allow once".
    let (mut pending, mut state, mut rx) = open_prompt(Instant::now() + Duration::from_secs(60));
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(super::resolve_prompt(&mut pending, &mut state, &enter));
    assert!(pending.is_some(), "an unarmed prompt was answered");
    assert!(rx.try_recv().is_err());
}

#[test]
fn an_open_prompt_swallows_prose_instead_of_answering_or_leaking_it() {
    // "and also": `a` used to grant a remembered rule, and the letters the
    // prompt did not want fell through into the draft.
    let (mut pending, mut state, mut rx) = open_prompt(Instant::now());
    for ch in "and also".chars() {
        let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        assert!(
            super::resolve_prompt(&mut pending, &mut state, &key),
            "{ch}"
        );
    }
    assert!(pending.is_some());
    assert!(rx.try_recv().is_err());

    let three = KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE);
    assert!(super::resolve_prompt(&mut pending, &mut state, &three));
    assert!(!rx.try_recv().expect("answered").allow);
}
