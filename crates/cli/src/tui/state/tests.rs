use super::*;
use journal::{CallId, Outcome};

/// The transcript's notices, in order.
fn notice_texts(state: &TuiState) -> Vec<&str> {
    state
        .transcript
        .iter()
        .filter_map(|item| match item {
            Item::Notice { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The banner's held errors, in order.
fn error_texts(state: &TuiState) -> Vec<&str> {
    state
        .pending_messages
        .iter()
        .map(|notice| notice.text.as_str())
        .collect()
}

fn status() -> Status {
    Status {
        model: "mock".into(),
        effort: None,
        execution_mode: ExecutionMode::Interactive,
        total_tokens: 0,
        context_tokens: 0,
        context_window: None,
        cwd: "/repo".into(),
    }
}

fn reduce_all(events: Vec<UiEvent>) -> TuiState {
    let mut state = TuiState::new(status());
    for event in events {
        reduce(&mut state, event);
    }
    state
}

#[test]
fn a_plan_call_becomes_the_checklist_and_the_next_one_replaces_it() {
    let plan = |call: &str, args: serde_json::Value| UiEvent::ToolStarted {
        call: CallId::new(call.into()),
        name: "plan".into(),
        args,
    };
    let state = reduce_all(vec![
        plan(
            "toolu_1",
            serde_json::json!({"steps": ["read", "edit", "test"], "active_step": 1}),
        ),
        plan(
            "toolu_2",
            serde_json::json!({"steps": ["read", "edit", "test"], "active_step": 3, "status": "blocked"}),
        ),
    ]);
    assert_eq!(
        state.plan,
        Some(PlanDisplay {
            active: Some(3),
            progress: PlanProgress::Blocked,
            steps: vec!["read".into(), "edit".into(), "test".into()],
        })
    );

    let state = reduce_all(vec![plan("toolu_3", serde_json::json!({"steps": []}))]);
    assert_eq!(state.plan, None, "a plan with no steps draws nothing");
}

#[test]
fn text_deltas_append_to_one_assistant_item() {
    let state = reduce_all(vec![
        UiEvent::TurnStarted { user: "hi".into() },
        UiEvent::TextDelta { text: "hel".into() },
        UiEvent::TextDelta { text: "lo".into() },
        UiEvent::TurnEnded {
            stop: engine::Stop::Done,
        },
    ]);
    assert!(matches!(
        state.transcript.as_slice(),
        [Item::User(u), Item::Assistant(a), Item::TurnSummary(_)] if u == "hi" && a == "hello"
    ));
    assert!(!state.streaming);
}

#[test]
fn a_tool_runs_then_finishes_in_place() {
    let call = CallId::new("toolu_1".into());
    let state = reduce_all(vec![
        UiEvent::TurnStarted {
            user: "read it".into(),
        },
        UiEvent::ToolStarted {
            call: call.clone(),
            name: "read".into(),
            args: serde_json::json!({"path": "/repo/a.rs"}),
        },
        UiEvent::ToolFinished {
            call: call.clone(),
            outcome: Outcome::Ok {
                content: "body".into(),
            },
        },
        UiEvent::TurnEnded {
            stop: engine::Stop::Done,
        },
    ]);
    let tool = state
        .transcript
        .iter()
        .find_map(|item| match item {
            Item::Tool(view) => Some(view),
            _ => None,
        })
        .unwrap();
    assert_eq!(tool.name, "read");
    assert_eq!(tool.args_summary, "/repo/a.rs");
    assert_eq!(tool.status, ToolStatus::Done);
    assert_eq!(tool.body.as_deref(), Some("body"));
}

#[test]
fn turn_reset_drops_the_in_flight_assistant_message() {
    // The provider streamed half a turn, then restarted it. The dead text
    // must not survive into the transcript: without a reset the UI renders
    // text from an attempt the model never finished.
    let state = reduce_all(vec![
        UiEvent::TurnStarted { user: "hi".into() },
        UiEvent::TextDelta {
            text: "dead attem".into(),
        },
        UiEvent::TurnReset {},
        UiEvent::TextDelta {
            text: "real text".into(),
        },
        UiEvent::TurnEnded {
            stop: engine::Stop::Done,
        },
    ]);
    assert!(matches!(
        state.transcript.as_slice(),
        [Item::User(_), Item::Assistant(a), Item::TurnSummary(_)] if a == "real text"
    ));
}

#[test]
fn usage_updates_the_status_totals() {
    let state = reduce_all(vec![UiEvent::Usage {
        usage: journal::Usage::new(1, 2, 0, 0),
        turn: journal::Usage::new(1, 2, 0, 0),
        total_tokens: 4500,
    }]);
    assert_eq!(state.status.total_tokens, 4500);
}

#[test]
fn usage_sets_context_tokens_including_cache_read() {
    // The context-window count must include `cache_read` (a cached token
    // still occupies the window), which `total_tokens` deliberately drops.
    // 100 input + 9 cache_read + 0 cache_write + 20 output = 129 in play.
    let state = reduce_all(vec![UiEvent::Usage {
        usage: journal::Usage::new(100, 20, 9, 0),
        turn: journal::Usage::new(100, 20, 9, 0),
        total_tokens: 120,
    }]);
    assert_eq!(state.status.context_tokens, 129);
    assert_eq!(
        state.status.total_tokens, 120,
        "runaway total excludes cache_read"
    );
}

#[test]
fn a_failed_turn_pushes_an_error_and_clears_streaming() {
    let state = reduce_all(vec![
        UiEvent::TurnStarted { user: "hi".into() },
        UiEvent::Failed {
            message: "stream broke".into(),
        },
    ]);
    assert!(!state.streaming);
    assert!(matches!(
        state.transcript.last(),
        Some(Item::Error(m)) if m == "stream broke"
    ));
}

#[test]
fn rebuild_transcript_replays_the_recorded_conversation() {
    // What `-c` and `/resume` open on: user turns, assistant text, thinking
    // (collapsed), and tool calls closed by their results — the same shapes
    // `reduce` builds live.
    let call = journal::CallId::new("toolu_1".into());
    let records = vec![
        journal::Record {
            at: std::time::SystemTime::UNIX_EPOCH,
            id: journal::RecordId::new(),
            kind: journal::RecordKind::UserMessage {
                text: "read it".into(),
            },
            parent: None,
            session: journal::SessionId::new(),
        },
        journal::Record {
            at: std::time::SystemTime::UNIX_EPOCH,
            id: journal::RecordId::new(),
            kind: journal::RecordKind::ModelTurn(journal::ModelTurn::new(
                vec![
                    journal::Block::Thinking(journal::BlockThinking::new(
                        "sig".into(),
                        "pondering".into(),
                    )),
                    journal::Block::Text {
                        text: "on it".into(),
                    },
                ],
                journal::StopReason::ToolUse,
                journal::Usage::zero(),
            )),
            parent: None,
            session: journal::SessionId::new(),
        },
        journal::Record {
            at: std::time::SystemTime::UNIX_EPOCH,
            id: journal::RecordId::new(),
            kind: journal::RecordKind::ToolCall(journal::ToolCall::new(
                call.clone(),
                "read".into(),
                serde_json::json!({"path": "/repo/a.rs"}),
            )),
            parent: None,
            session: journal::SessionId::new(),
        },
        journal::Record {
            at: std::time::SystemTime::UNIX_EPOCH,
            id: journal::RecordId::new(),
            kind: journal::RecordKind::ToolResult(journal::ToolResult::new(
                call.clone(),
                journal::Outcome::Ok {
                    content: "body".into(),
                },
            )),
            parent: None,
            session: journal::SessionId::new(),
        },
    ];
    let items = rebuild_transcript(&records);
    assert!(matches!(&items[0], Item::User(t) if t == "read it"));
    assert!(
        matches!(&items[1], Item::Thinking { text, collapsed: true, .. } if text == "pondering")
    );
    assert!(matches!(&items[2], Item::Assistant(t) if t == "on it"));
    match &items[3] {
        Item::Tool(view) => {
            assert_eq!(view.name, "read");
            assert_eq!(view.status, ToolStatus::Done);
            assert_eq!(view.body.as_deref(), Some("body"));
        }
        other => panic!("expected a tool, got {other:?}"),
    }
}

#[test]
fn rebuild_transcript_closes_a_call_the_journal_left_open() {
    // A turn cancelled mid-call never recorded a result; the rebuilt view
    // must not show a spinner for work that stopped with the session.
    let call = journal::CallId::new("toolu_2".into());
    let records = vec![journal::Record {
        at: std::time::SystemTime::UNIX_EPOCH,
        id: journal::RecordId::new(),
        kind: journal::RecordKind::ToolCall(journal::ToolCall::new(
            call,
            "shell".into(),
            serde_json::json!({"command": "make"}),
        )),
        parent: None,
        session: journal::SessionId::new(),
    }];
    let items = rebuild_transcript(&records);
    match &items[0] {
        Item::Tool(view) => assert_eq!(view.status, ToolStatus::TimedOut),
        other => panic!("expected a tool, got {other:?}"),
    }
}

#[test]
fn notify_puts_the_message_in_the_transcript_not_the_banner() {
    let mut state = TuiState::new(status());
    state.notify("stored a credential for Anthropic");
    assert_eq!(notice_texts(&state), ["Stored a credential for Anthropic"]);
    assert!(
        state.pending_messages.is_empty(),
        "the banner is for errors"
    );
}

#[test]
fn notify_capitalizes_the_first_word_of_new_notifications() {
    let mut state = TuiState::new(status());
    state.notify("resumed session");
    state.notify("  leading whitespace preserved");
    state.notify("Already capitalized");
    state.notify_error("failed to connect");
    assert_eq!(
        notice_texts(&state),
        [
            "Resumed session",
            "  Leading whitespace preserved",
            "Already capitalized",
        ]
    );
    assert_eq!(error_texts(&state), ["Failed to connect"]);
}

#[test]
fn a_second_notify_does_not_erase_the_first() {
    // The device flow's code, immediately followed by its "open in
    // browser?" prompt with no redraw between them, must not lose the code
    // to the second message.
    let mut state = TuiState::new(status());
    state.notify("go to https://github.com/login/device and enter code ABCD-1234");
    state.notify("open that URL in your browser now? [Y/n]");
    assert_eq!(
        notice_texts(&state),
        [
            "Go to https://github.com/login/device and enter code ABCD-1234",
            "Open that URL in your browser now? [Y/n]",
        ]
    );
}

#[test]
fn a_notice_repeated_back_to_back_is_shown_once() {
    // Four `!` commands in a row left four copies of the same advice. A
    // repeat with something else between them is a new event and shows.
    let mut state = TuiState::new(status());
    let advice = "the output goes to the agent with your next message";
    state.notify(advice);
    state.notify(advice);
    state.notify("queued (1)");
    state.notify(advice);
    assert_eq!(
        notice_texts(&state),
        [
            "The output goes to the agent with your next message",
            "Queued (1)",
            "The output goes to the agent with your next message",
        ]
    );
}

#[test]
fn a_long_notice_opens_folded_and_a_short_one_whole() {
    let mut state = TuiState::new(status());
    state.notify("one line");
    state.notify(
        (1..=NOTICE_FOLD_LINES + 1)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let folds: Vec<bool> = state
        .transcript
        .iter()
        .filter_map(|item| match item {
            Item::Notice { collapsed, .. } => Some(*collapsed),
            _ => None,
        })
        .collect();
    assert_eq!(folds, [false, true]);
}

#[test]
fn a_notice_posted_mid_stream_does_not_split_the_reply() {
    // A reply broken into two assistant items around the notice would
    // render as two messages and lose markdown that spans the break.
    let mut state = TuiState::new(status());
    reduce(&mut state, UiEvent::TextDelta { text: "so ".into() });
    state.notify("switched to auto mode");
    reduce(&mut state, UiEvent::TextDelta { text: "far".into() });
    assert!(
        matches!(
            state.transcript.as_slice(),
            [Item::Assistant(text), Item::Notice { .. }] if text == "so far"
        ),
        "{:?}",
        state.transcript
    );
}

#[test]
fn a_turn_reset_keeps_a_notice_posted_mid_stream() {
    let mut state = TuiState::new(status());
    reduce(
        &mut state,
        UiEvent::TextDelta {
            text: "dead attempt".into(),
        },
    );
    state.notify("switched to auto mode");
    reduce(&mut state, UiEvent::TurnReset {});
    assert!(
        matches!(state.transcript.as_slice(), [Item::Notice { .. }]),
        "{:?}",
        state.transcript
    );
}

#[test]
fn an_error_is_held_in_the_banner_until_dismissed() {
    // "Could not store credential" vanished on the same timer as every
    // command result, before it could be read. Only Esc or `/clear` drops it.
    let mut state = TuiState::new(status());
    state.notify_error("could not store credential: permission denied");
    assert!(state.banner_sticky());
    assert!(notice_texts(&state).is_empty(), "not in the transcript");
    state.clear_banner();
    assert!(!state.banner_sticky());
}

#[test]
fn a_repeated_error_replaces_its_copy_instead_of_stacking() {
    let mut state = TuiState::new(status());
    state.notify_error("could not fetch Copilot models");
    state.notify_error("could not store credential");
    state.notify_error("could not fetch Copilot models");
    assert_eq!(
        error_texts(&state),
        [
            "Could not store credential",
            "Could not fetch Copilot models"
        ],
        "one copy, moved to the newest"
    );
}

#[test]
fn a_secret_input_masks_one_star_per_character_not_per_byte() {
    let mut secret = SecretInput::new(ProviderId::Anthropic);
    assert_eq!(secret.masked(), "");
    assert!(secret.is_empty());
    secret.push('k');
    secret.push('\u{e9}'); // two bytes, one character
    secret.push('y');
    assert_eq!(secret.secret(), "k\u{e9}y");
    assert_eq!(secret.masked(), "***", "one star per character");
    assert!(!secret.is_empty());
    assert!(secret.pop());
    assert_eq!(secret.secret(), "k\u{e9}");
    assert_eq!(secret.masked(), "**");
    // Popping an empty entry reports that nothing was deleted.
    let mut empty = SecretInput::new(ProviderId::ZAi);
    assert!(!empty.pop());
}

#[test]
fn a_pasted_secret_is_trimmed_before_it_joins_the_buffer() {
    // The clipboard path: a key copied out of a provider dashboard
    // arrives with the newline the selection carried. Storing that
    // newline would corrupt the key, so the ends are trimmed -- and a
    // paste into an entry that already has typed characters appends,
    // like every other input.
    let mut secret = SecretInput::new(ProviderId::Anthropic);
    secret.push_str("  sk-ant-pasted\r\n");
    assert_eq!(secret.secret(), "sk-ant-pasted");
    assert_eq!(secret.masked().chars().count(), 13);

    secret.push_str("-tail");
    assert_eq!(secret.secret(), "sk-ant-pasted-tail");
}

#[test]
fn an_acceptance_note_replaces_its_predecessor() {
    // Auto mode answers a prompt per tool call, so notes arrive in bursts.
    // One transient line means the newest replaces the older one -- the
    // opposite of the banner, which appends precisely because its messages
    // must all stay readable. Stacking acceptances was the wall of
    // `Auto-accepted:` lines this display replaced.
    let mut state = TuiState::new(status());
    state.note_auto_accepted("run `sh -c make check`".into());
    state.note_auto_accepted("edit crates/cli/src/main.rs".into());
    assert_eq!(
        state.auto_accepted_line(),
        Some("edit crates/cli/src/main.rs"),
        "only the newest note shows"
    );
    assert_eq!(
        state.pending_messages.len(),
        0,
        "the note is not banner chrome"
    );
}

#[test]
fn an_acceptance_note_expires_even_mid_turn() {
    // The note is a per-acceptance fact, not a banner the turn holds: a
    // tool that runs long after its acceptance must not pin the line over
    // the transcript for the whole run.
    let mut state = TuiState::new(status());
    state.note_auto_accepted("run `sh -c make check`".into());
    state.streaming = true;
    assert!(
        state.auto_accepted_expiry().is_some(),
        "the note's clock runs while a turn streams"
    );

    // Back-date the note past its timeout, the way a long tool call would.
    let stale = Instant::now().checked_sub(AUTO_ACCEPT_TIMEOUT + Duration::from_secs(1));
    if let Some(note) = &mut state.auto_accepted {
        note.at = stale.expect("a timeout-sized step back fits an Instant");
    }
    assert_eq!(
        state.auto_accepted_line(),
        None,
        "an expired note does not show"
    );
    assert_eq!(
        state.auto_accepted_expiry(),
        Some(Duration::ZERO),
        "an expired note asks to be cleared on the next tick"
    );
    state.clear_auto_accepted();
    assert_eq!(
        state.auto_accepted_expiry(),
        None,
        "a cleared note has no timer"
    );
}

#[test]
fn a_multi_line_command_shows_its_line_break_in_the_header() {
    // A span drops `\n`, so this rendered as `echo arm -rf build`.
    let summary = summarize_args(
        "shell",
        &serde_json::json!({"command": "echo a\nrm -rf build"}),
    );
    assert_eq!(summary, "echo a ⏎ rm -rf build");
}

#[test]
fn args_summary_picks_the_named_field_and_truncates() {
    let call = CallId::new("c".into());
    let long = "x".repeat(80);
    let state = reduce_all(vec![UiEvent::ToolStarted {
        call,
        name: "read".into(),
        args: serde_json::json!({"path": long}),
    }]);
    let tool = match state.transcript.last() {
        Some(Item::Tool(view)) => view,
        other => panic!("expected a tool, got {other:?}"),
    };
    assert_eq!(tool.args_summary.chars().count(), 61, "60 chars + ellipsis");
    assert!(tool.args_summary.ends_with('…'));
}

#[test]
fn format_age_renders_compact_relative_durations() {
    let base = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    assert_eq!(format_age_from(base, base), "just now");
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(30)),
        "30s ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(5 * 60)),
        "5m ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(4 * 60 + 45)),
        "4m 45s ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(2 * 3600)),
        "2h ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(3 * 86400)),
        "3d ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(2 * 7 * 86400)),
        "2w ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(3 * 30 * 86400)),
        "3mo ago"
    );
    assert_eq!(
        format_age_from(base, base + Duration::from_secs(2 * 365 * 86400)),
        "2y ago"
    );
}

/// A turn with one tool call that finished with `outcome`.
fn one_call(name: &str, args: serde_json::Value, outcome: Outcome) -> TuiState {
    let call = CallId::new("c".into());
    reduce_all(vec![
        UiEvent::TurnStarted { user: "go".into() },
        UiEvent::ToolStarted {
            call: call.clone(),
            name: name.into(),
            args,
        },
        UiEvent::ToolFinished { call, outcome },
    ])
}

fn last_tool(state: &TuiState) -> &ToolView {
    state
        .transcript
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::Tool(view) => Some(view),
            _ => None,
        })
        .expect("a tool row")
}

#[test]
fn a_command_that_exits_non_zero_is_a_failure_with_its_code() {
    // The tool reports it as `Ok` so the model keeps the output; drawn as
    // `Ok`, a failing test run was a green tick.
    let state = one_call(
        "shell",
        serde_json::json!({"command": "pytest"}),
        Outcome::Ok {
            content: "1 failed\n[exit status 1]\n".into(),
        },
    );
    let tool = last_tool(&state);
    assert_eq!(tool.status, ToolStatus::Failed);
    assert_eq!(tool.result_note.as_deref(), Some("exit 1"));
    // Only a command's trailer counts: `grep` exits 1 for "no matches".
    let state = one_call(
        "grep",
        serde_json::json!({"pattern": "x"}),
        Outcome::Ok {
            content: "[exit status 1]\n".into(),
        },
    );
    let tool = last_tool(&state);
    assert_eq!(tool.status, ToolStatus::Done);
    assert_eq!(tool.result_note.as_deref(), Some("no matches"));
}

#[test]
fn a_tool_row_names_its_precise_target_and_what_it_found() {
    assert_eq!(
        summarize_args(
            "read",
            &serde_json::json!({"path": "server.py", "offset": 30, "limit": 40})
        ),
        "server.py:30-69"
    );
    assert_eq!(
        summarize_args("read", &serde_json::json!({"path": "server.py"})),
        "server.py"
    );
    assert_eq!(
        summarize_args("grep", &serde_json::json!({"pattern": "def SetVal"})),
        "\"def SetVal\" ."
    );
    // Matches are `path:line:text`; a context line or a bare path is not one.
    let state = one_call(
        "grep",
        serde_json::json!({"pattern": "fn"}),
        Outcome::Ok {
            content: "a.rs:1:fn a\na.rs-2-ctx\nb.rs:9:fn b".into(),
        },
    );
    assert_eq!(last_tool(&state).result_note.as_deref(), Some("2 matches"));
}

#[test]
fn a_turn_ends_with_what_it_took() {
    let mut state = TuiState::new(status());
    state.status.total_tokens = 1_000;
    let finish = |call: &str, name: &str, content: &str| {
        [
            UiEvent::ToolStarted {
                call: CallId::new(call.into()),
                name: name.into(),
                args: serde_json::json!({}),
            },
            UiEvent::ToolFinished {
                call: CallId::new(call.into()),
                outcome: Outcome::Ok {
                    content: content.into(),
                },
            },
        ]
    };
    reduce(&mut state, UiEvent::TurnStarted { user: "go".into() });
    // Back-dated, so the elapsed time is a whole number of seconds.
    state.turn_started_at = Instant::now().checked_sub(Duration::from_secs(34));
    for event in finish("e", EDIT_TOOL, "@@ -1 +1 @@")
        .into_iter()
        .chain(finish("s", "shell", "boom\n[exit status 2]"))
        .chain(finish("ok", "shell", "fine"))
    {
        reduce(&mut state, event);
    }
    reduce(
        &mut state,
        UiEvent::Usage {
            // The last round's is smaller than the turn's: the line must read
            // the turn's, or a turn of many rounds reports one round's cost.
            usage: Usage::new(5_000, 300, 0, 0),
            turn: Usage::new(9_000, 700, 2_000, 0),
            total_tokens: 6_300,
        },
    );
    reduce(&mut state, UiEvent::TurnEnded { stop: Stop::Done });
    let Some(Item::TurnSummary(summary)) = state.transcript.last() else {
        panic!(
            "the turn closes on its summary: {:?}",
            state.transcript.last()
        );
    };
    assert_eq!(summary.edits, 1);
    assert_eq!(summary.failed_commands, 1, "the passing command is not one");
    assert_eq!(
        summary.uploaded, 11_000,
        "every round's prompt, cached included"
    );
    assert_eq!(
        summary.downloaded, 700,
        "every round's output, not the last one's"
    );
    assert!(summary.finished);
    assert_eq!(summary.elapsed.as_secs(), 34);
}

#[test]
fn a_thinking_block_learns_its_duration_when_the_model_moves_on() {
    let mut state = reduce_all(vec![
        UiEvent::TurnStarted { user: "go".into() },
        UiEvent::ThinkingDelta { text: "hm".into() },
        UiEvent::ThinkingDelta { text: "m".into() },
    ]);
    assert!(matches!(
        state.transcript.last(),
        Some(Item::Thinking { duration: None, .. })
    ));
    reduce(&mut state, UiEvent::TextDelta { text: "so".into() });
    assert!(matches!(
        state.transcript.iter().rev().nth(1),
        Some(Item::Thinking { duration: Some(_), text, .. }) if text == "hmm"
    ));
}
