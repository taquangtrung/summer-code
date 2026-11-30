use super::*;
use journal::CallId;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;

use provider::{PROFILES, ProviderId};

use crate::tui::state::{Status, ToolView, reduce};

fn status() -> Status {
    Status {
        model: "mock".into(),
        effort: None,
        execution_mode: crate::mode::ExecutionMode::Interactive,
        total_tokens: 0,
        context_tokens: 0,
        context_window: None,
        cwd: "/repo".into(),
    }
}

#[test]
fn a_streaming_turn_renders_its_text_and_a_working_indicator() {
    // While a turn streams, the conversation area shows the assistant text
    // and a working progress line at its tail, rather than an editable
    // prompt. Snapshot, not pixel-perfect: assert the streamed text and the
    // progress line both land in the buffer. The terminal is untestable;
    // this is the next best thing.
    let mut state = crate::tui::state::TuiState::new(status());
    for event in [
        engine::UiEvent::TurnStarted {
            user: "hello".into(),
        },
        engine::UiEvent::TextDelta {
            text: "streaming reply".into(),
        },
    ] {
        reduce(&mut state, event);
    }
    assert!(state.streaming);
    let input = InputEditor::new();

    // Tall enough that the transcript holds the user line, a blank, the
    // streamed reply, and the progress line all at once.
    let backend = TestBackend::new(40, 8);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let buffer = terminal.backend().buffer();
    let rendered: String = buffer
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("streaming reply"),
        "the streamed text is in the live region"
    );
    assert!(
        rendered.contains("working"),
        "the progress line rides the tail of the conversation: {rendered}"
    );
}

#[test]
fn the_progress_line_shows_the_turns_elapsed_seconds() {
    // Pin the format Claude Code uses: a working glyph plus elapsed time.
    // Back-date the start three seconds so a whole second is unambiguous.
    let mut state = crate::tui::state::TuiState::new(status());
    state.streaming = true;
    state.turn_started_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(3));
    let input = InputEditor::new();

    let backend = TestBackend::new(40, 8);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("working… 3s"),
        "elapsed seconds since the turn started: {rendered}"
    );
}

#[test]
fn the_progress_line_shows_thinking_and_realtime_token_counts() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.streaming = true;
    state.turn_started_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(4));
    state.transcript.push(crate::tui::state::Item::Thinking {
        text: "planning next step".into(),
        collapsed: true,
        duration: None,
    });
    state.turn_uploaded_tokens = 1500;
    state.turn_downloaded_tokens = 80;
    let input = InputEditor::new();

    let backend = TestBackend::new(60, 8);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("thinking… 4s (↑1.5k, ↓80)"),
        "thinking with real-time tokens: {rendered}"
    );
}

#[test]
fn a_pending_login_shows_its_status_instead_of_the_editable_prompt() {
    // The bug this catches: the device-flow login's own key-reading loop
    // owns every keystroke while it runs, so if the prompt area kept
    // showing the normal editable `> ` prompt underneath it, typing would
    // look like it should do something and silently do nothing instead.
    let mut state = crate::tui::state::TuiState::new(status());
    state.pending_login = Some("waiting for GitHub…".into());
    let input = InputEditor::new();

    let backend = TestBackend::new(40, 5);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("waiting for GitHub"), "{rendered}");
    assert!(
        !rendered.contains("› "),
        "the editable prompt marker must not also render: {rendered}"
    );
}

#[test]
fn a_pending_secret_entry_renders_masked_not_the_key() {
    // The whole point of the entry box: the label and one `*` per
    // character render, the typed key never does, and the editable
    // prompt is not shown underneath (its keys would go to the box).
    let mut state = crate::tui::state::TuiState::new(status());
    let mut secret = crate::tui::state::SecretInput::new(provider::ProviderId::Anthropic);
    for ch in "sk-ant-maskme".chars() {
        secret.push(ch);
    }
    state.pending_secret = Some(secret);
    let input = InputEditor::new();

    let backend = TestBackend::new(48, 5);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("Anthropic API key:"), "{rendered}");
    assert!(
        rendered.contains("*************"),
        "one star per character: {rendered}"
    );
    assert!(
        !rendered.contains("sk-ant-maskme"),
        "the key itself must never render: {rendered}"
    );
    assert!(
        !rendered.contains("› "),
        "the editable prompt marker must not also render: {rendered}"
    );
}

#[test]
fn a_long_masked_line_clips_to_the_box_width() {
    // A pasted key is often 100+ characters; at a normal terminal width
    // the star run must clip inside the box (not wrap or push the hint
    // off), and the frame must still draw -- the cursor clamps to the
    // edge rather than off-frame.
    let mut state = crate::tui::state::TuiState::new(status());
    let mut secret = crate::tui::state::SecretInput::new(provider::ProviderId::OpenAi);
    for _ in 0..80 {
        secret.push('*');
    }
    state.pending_secret = Some(secret);
    let input = InputEditor::new();

    let backend = TestBackend::new(30, 5);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .expect("a long mask draws rather than panics");

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("OpenAI API key:"), "{rendered}");
    assert!(
        !rendered.contains("*".repeat(20).as_str()),
        "an 80-star mask cannot fit a 30-column box: {rendered}"
    );
}

#[test]
fn a_held_error_banner_says_how_it_leaves() {
    // An error banner stays until dismissed; without the hint that reads
    // as a stuck UI rather than a choice.
    let mut state = crate::tui::state::TuiState::new(status());
    state.notify_error("could not store credential: permission denied");
    let input = InputEditor::new();

    let backend = TestBackend::new(50, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("Could not store credential"),
        "{rendered}"
    );
    assert!(rendered.contains("(Esc to dismiss)"), "{rendered}");

    // An ordinary notice carries no hint: it leaves on its own.
    let mut info = crate::tui::state::TuiState::new(status());
    info.notify("logged in to Anthropic.");
    terminal
        .draw(|frame| view(&mut info, &input, frame))
        .unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(!rendered.contains("Esc to dismiss"), "{rendered}");
}

#[test]
fn the_end_of_a_wide_character_reply_can_be_seen() {
    // Each CJK character takes two cells. Counted as one, the reply wrapped
    // to more rows than the scroll knew of, and its tail sat below the fold.
    let mut state = crate::tui::state::TuiState::new(status());
    let reply = format!("{}終わり", "漢字".repeat(120));
    state
        .transcript
        .push(crate::tui::state::Item::Assistant(reply));
    let input = InputEditor::new();
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("終"),
        "the last characters are off screen"
    );
}

#[test]
fn a_transcript_taller_than_u16_rows_still_shows_its_newest_line() {
    // The scroll offset was one `u16` for the whole transcript, and wrapped
    // past 65,535 rows, showing a slice from the middle of the session.
    let lines: Vec<Line<'_>> = (0..70_000).map(|n| Line::raw(format!("row {n}"))).collect();
    let window = tail_window(&lines, 80, 10, 0);
    assert_eq!(window.start, 70_000 - 10);
    assert_eq!(window.scroll, 0);
    let up = tail_window(&lines, 80, 10, 69_995);
    assert_eq!(up.scroll_up, 70_000 - 10, "clamped at the top");
    assert_eq!(up.start, 0);
}

#[test]
fn only_a_real_diff_is_coloured_as_one() {
    // `ls -l` lines start with `-`, which the diff tint read as removals.
    assert!(!is_unified_diff("-rw-r--r-- 1 me me 10 a.rs\n+ not a hunk"));
    assert!(is_unified_diff("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new"));
}

#[test]
fn a_tab_indented_body_keeps_its_indentation() {
    // ratatui drops control characters, so a tab vanished outright.
    let view = ToolView {
        call: CallId::new("c".into()),
        name: "shell".into(),
        args_summary: "cat Makefile".into(),
        status: ToolStatus::Done,
        body: Some("all:\n\tcargo build".into()),
        collapsed: false,
        result_note: None,
    };
    let rendered: String = tool_text_with(&view, false)
        .lines
        .iter()
        .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
        .collect();
    assert!(rendered.contains("    cargo build"), "{rendered}");
}

#[test]
fn every_queued_message_shows_as_waiting() {
    // A second queued message used to replace the first, and neither was
    // shown, so a message submitted mid-turn looked like it had vanished.
    let mut state = crate::tui::state::TuiState::new(status());
    state.queued = vec!["first follow-up".into(), "second\nwith more".into()];
    let input = InputEditor::new();
    let mut terminal = Terminal::new(TestBackend::new(46, 12)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("queued: first follow-up"), "{rendered}");
    assert!(rendered.contains("queued: second"), "{rendered}");
}

#[test]
fn an_empty_session_opens_on_the_welcome_screen_and_leaves_it_on_the_first_message() {
    let render = |state: &mut crate::tui::state::TuiState| -> String {
        let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
        terminal
            .draw(|frame| view(state, &InputEditor::new(), frame))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol().to_string())
            .collect()
    };
    let mut state = crate::tui::state::TuiState::new(status());
    let screen = render(&mut state);
    assert!(screen.contains("summer-code"), "{screen}");
    assert!(screen.contains("? shortcuts"), "the hints: {screen}");

    state.transcript.push(Item::User("hello".into()));
    let screen = render(&mut state);
    assert!(!screen.contains("? shortcuts"), "{screen}");
}

#[test]
fn a_rule_spans_the_window_whatever_its_width() {
    let mut text =
        crate::tui::markdown::render_markdown("before\n\n---\n\n```rust\nfn main() {}\n```");
    fit_rules(&mut text.lines, 50);
    let widths: Vec<usize> = text
        .lines
        .iter()
        .filter(|line| line.to_string().contains('─'))
        .map(Line::width)
        .collect();
    assert_eq!(widths, [50, 50, 50], "rule, fence header, fence footer");
}

#[test]
fn a_scrolled_back_view_stays_put_as_output_arrives_and_says_so() {
    let rows_of = |state: &mut crate::tui::state::TuiState| -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|frame| view(state, &InputEditor::new(), frame))
            .unwrap();
        let buf = terminal.backend().buffer();
        buf.content()
            .chunks(usize::from(buf.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    };
    let mut state = crate::tui::state::TuiState::new(status());
    for n in 0..30 {
        state.transcript.push(Item::Assistant(format!("reply {n}")));
    }
    state.scroll_up = 6;
    let before = rows_of(&mut state);
    assert!(
        before.iter().any(|r| r.contains("rows below")),
        "the view says it has left the tail: {before:?}"
    );

    state.transcript.push(Item::Assistant("late reply".into()));
    let after = rows_of(&mut state);
    assert_eq!(after[0], before[0], "new output must not move the view");
    assert!(!after.iter().any(|r| r.contains("late reply")), "{after:?}");

    state.scroll_up = 0;
    let following = rows_of(&mut state);
    assert!(
        !following.iter().any(|r| r.contains("rows below")),
        "{following:?}"
    );
}

#[test]
fn the_welcome_banner_sits_at_the_top_and_leaves_the_rows_above_the_prompt_empty() {
    let mut terminal = Terminal::new(TestBackend::new(90, 20)).unwrap();
    let mut state = crate::tui::state::TuiState::new(status());
    terminal
        .draw(|frame| view(&mut state, &InputEditor::new(), frame))
        .unwrap();
    let buf = terminal.backend().buffer();
    let rows: Vec<String> = buf
        .content()
        .chunks(usize::from(buf.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect();
    assert!(
        rows[1].contains("summer-code"),
        "the banner is on top, under its frame: {rows:?}"
    );
    // The input box's top rule: the first rule row under the card's frame.
    let rule = rows
        .iter()
        .position(|r| r.starts_with('─'))
        .expect("the input box's top rule");
    assert!(
        rows[rule - 1].trim().is_empty(),
        "nothing crowds the prompt: {rows:?}"
    );
}

#[test]
fn the_welcome_card_frames_its_rows_or_drops_the_frame_when_narrow() {
    let render = |width: u16| {
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        let mut state = crate::tui::state::TuiState::new(status());
        terminal
            .draw(|frame| view(&mut state, &InputEditor::new(), frame))
            .unwrap();
        frame_rows(&terminal)
    };
    let rows = render(90);
    assert!(rows[0].starts_with('╭'), "{rows:#?}");
    let right = rows[0].trim_end().chars().count();
    assert!(
        rows[1..4]
            .iter()
            .all(|row| row.starts_with('│') && row.trim_end().chars().count() == right),
        "every row closes on the same column: {rows:#?}"
    );
    assert!(rows[1].contains("summer-code"));
    let narrow = render(20);
    assert!(narrow[0].contains("summer-code"), "{narrow:#?}");
}

#[test]
fn a_path_under_home_is_written_with_a_tilde() {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        home_relative(&format!("{home}{sep}src")),
        format!("~{sep}src")
    );
    assert_eq!(home_relative(&home), "~");
    assert_eq!(
        home_relative(&format!("{home}x")),
        format!("{home}x"),
        "a sibling, not a child"
    );
}

#[test]
fn the_context_warning_appears_near_the_compaction_point_not_the_window() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.context_budget = Some(100_000);
    state.status.context_tokens = 79_000;
    assert!(context_warning(&state).is_none(), "79% is not close yet");
    state.status.context_tokens = 85_000;
    let line: String = context_warning(&state)
        .expect("85% of the way")
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert!(line.contains("85%") && line.contains("/compact"), "{line}");
    state.context_budget = None;
    assert!(context_warning(&state).is_none(), "no budget, no guess");
}

#[test]
fn a_plan_checklist_checks_what_is_done_and_marks_the_active_step() {
    let rows = |plan: &PlanDisplay| -> Vec<String> {
        plan_lines(plan)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    };
    let mut plan = PlanDisplay {
        active: Some(2),
        progress: PlanProgress::InProgress,
        steps: vec!["read".into(), "edit".into(), "test".into()],
    };
    assert_eq!(rows(&plan), ["plan 1/3", "☒ read", "▶ edit", "☐ test"]);

    plan.progress = PlanProgress::Completed;
    assert_eq!(
        rows(&plan),
        ["plan 3/3", "☒ read", "☒ edit", "☒ test"],
        "a completed plan checks every step, whatever its active step says"
    );

    plan.progress = PlanProgress::Blocked;
    assert_eq!(rows(&plan)[2], "✗ edit", "where it stalled");
}

#[test]
fn a_long_tool_body_folds_on_screen_and_unfolds_in_the_pager() {
    let view = ToolView {
        call: journal::CallId::new("toolu_x".into()),
        name: "shell".into(),
        args_summary: "cargo test".into(),
        status: ToolStatus::Done,
        body: Some((1..=50).map(|n| format!("line {n}\n")).collect()),
        collapsed: false,
        result_note: None,
    };
    let screen = tool_text_with(&view, false).to_string();
    assert!(
        screen.contains("line 20") && !screen.contains("line 21"),
        "{screen}"
    );
    assert!(screen.contains("… +30 lines (Ctrl+O for all)"), "{screen}");
    let pager = tool_text_with(&view, true).to_string();
    assert!(pager.contains("line 50") && !pager.contains("+30 lines"));
}

#[test]
fn a_streaming_reply_never_enters_the_markdown_cache() {
    // Each frame of a growing reply is a new prefix. Cached, one reply
    // added an entry per token, filled the cache, and the clear that
    // followed threw away every finished rendering with it.
    let mut transcript = vec![Item::Assistant("finished reply".into())];
    let mut growing = String::new();
    transcript.push(Item::Assistant(String::new()));
    for n in 0..600 {
        growing.push_str(&format!("token{n} "));
        *transcript.last_mut().unwrap() = Item::Assistant(growing.clone());
        let _ = transcript_text(&transcript, true);
    }
    assert_eq!(
        crate::tui::markdown::render_cache_len(),
        1,
        "only the finished reply is cached"
    );

    let _ = transcript_text(&transcript, false);
    assert_eq!(
        crate::tui::markdown::render_cache_len(),
        2,
        "once the turn ends, the last reply is finished too"
    );
}

#[test]
fn a_prompt_diff_marks_the_changed_word_and_caps_its_length() {
    let before: String = (1..=60).map(|n| format!("line {n}\n")).collect();
    let after = before.replace("line 2\n", "line two\n");
    let lines = prompt_diff_lines(&tools::hunk_diff(&before, &after));
    // The hunk header is a quiet break between hunks; the change is what is
    // coloured.
    let header = &lines[0].spans[1];
    assert_eq!(header.content, "@@ -1,5 +1,5 @@");
    assert_eq!(header.style, theme::muted(), "{header:?}");
    let marked: Vec<&Span<'_>> = lines
        .iter()
        .flat_map(|line| &line.spans)
        .filter(|span| span.style.bg.is_some())
        .collect();
    assert_eq!(
        marked
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>(),
        ["2", "two"],
        "only the changed word is backgrounded, on each side"
    );

    let all_new: String = (1..=45).map(|n| format!("row {n}\n")).collect();
    let lines = prompt_diff_lines(&tools::hunk_diff("", &all_new));
    assert_eq!(lines.len(), MAX_PROMPT_DIFF_LINES + 1);
    let last = &lines[MAX_PROMPT_DIFF_LINES].spans[0].content;
    assert_eq!(last, "… 16 more lines", "45 rows and a header, 30 shown");
}

#[test]
fn a_permission_prompt_renders_below_the_conversation_in_transcript() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.transcript.push(crate::tui::state::Item::Assistant(
        "I will run tests now".into(),
    ));
    state.pending_prompt = Some(crate::tui::state::PromptDisplay {
        armed_at: std::time::Instant::now(),
        description: "run `sh -c make test`".into(),
        diff: None,
        offer: Some("allow run sh -c make test".into()),
        selected: 0,
    });
    let mut input = InputEditor::new();
    for ch in "draft".chars() {
        input.handle(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(ch),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ));
    }

    let backend = TestBackend::new(46, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("I will run tests now"),
        "the message: {rendered}"
    );
    assert!(rendered.contains("summer: run"), "the ask: {rendered}");
    assert!(rendered.contains("[1]"), "the offer: {rendered}");
    assert!(rendered.contains("●"), "bullet item: {rendered}");
    assert!(
        rendered.contains("› draft"),
        "the prompt renders underneath: {rendered}"
    );

    let rows: Vec<String> = {
        let buf = terminal.backend().buffer();
        let width = buf.area.width as usize;
        buf.content()
            .chunks(width)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect()
    };
    let msg_row = rows
        .iter()
        .position(|r| r.contains("I will run tests now"))
        .expect("msg");
    let ask_row = rows
        .iter()
        .position(|r| r.contains("summer: run"))
        .expect("ask");
    let input_row = rows
        .iter()
        .position(|r| r.contains("› draft"))
        .expect("prompt");
    assert!(
        msg_row < ask_row,
        "the ask renders right below the conversation"
    );
    assert!(ask_row < input_row, "the ask is above the input box");
}

#[test]
fn a_multi_line_user_prompt_renders_one_row_per_line() {
    // The paste case: a multi-line user turn must keep its shape in the
    // transcript, the same shape the input box showed while it was being
    // composed. The old renderer put the whole block in one Line, and
    // ratatui does not split a span on `\n`, so every pasted line mashed
    // into a single row with the newlines swallowed.
    let mut state = crate::tui::state::TuiState::new(status());
    state.transcript.push(crate::tui::state::Item::User(
        "line one\nline two\nline three".into(),
    ));
    let input = InputEditor::new();

    let backend = TestBackend::new(30, 8);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("› line one"),
        "marker on the first row: {rendered}"
    );
    assert!(
        rendered.contains("  line two") && rendered.contains("  line three"),
        "continuations on their own indented rows: {rendered}"
    );
}

#[test]
fn the_detail_pager_shows_thinking_and_tool_bodies_expanded() {
    // Ctrl+O is the surface for reading the detail: a collapsed transcript
    // (`ⓘ thinking`, a bare tool header) must expand inside the pager
    // without touching the transcript's own toggle state.
    let mut state = crate::tui::state::TuiState::new(status());
    state.transcript.push(crate::tui::state::Item::Thinking {
        text: "the model reasoned here".into(),
        collapsed: true,
        duration: None,
    });
    state
        .transcript
        .push(crate::tui::state::Item::Tool(crate::tui::state::ToolView {
            call: journal::CallId::new("toolu_1".into()),
            name: "read".into(),
            args_summary: "src/main.rs".into(),
            status: crate::tui::state::ToolStatus::Done,
            body: Some("fn main() {}".into()),
            collapsed: true,
            result_note: None,
        }));
    state.detail = Some(crate::tui::state::Detail::default());
    let input = InputEditor::new();

    let backend = TestBackend::new(40, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("the model reasoned here"), "{rendered}");
    assert!(rendered.contains("fn main() {}"), "{rendered}");
    assert!(rendered.contains("detail"), "the pager footer: {rendered}");
    // The state was not mutated: the transcript keeps its collapsed flags,
    // so closing the pager restores exactly what was there before.
    assert!(
        matches!(
            state.transcript.first(),
            Some(crate::tui::state::Item::Thinking {
                collapsed: true,
                duration: None,
                ..
            })
        ),
        "expansion is a rendering choice, not a state change"
    );
}

#[test]
fn an_idle_turn_renders_the_editable_prompt() {
    // When nothing streams, the prompt is editable: the `› ` marker and the
    // buffer are in the region, and the cursor is placed.
    let mut state = crate::tui::state::TuiState::new(status());
    let mut input = InputEditor::new();
    for ch in "hi".chars() {
        input.handle(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(ch),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ));
    }

    let backend = TestBackend::new(20, 3);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("› "), "the prompt marker is rendered");
    assert!(rendered.contains("hi"), "the input buffer is rendered");
}

#[test]
fn the_status_footer_is_two_rows_with_the_statusline_and_the_mode_on_the_first() {
    // Two footer rows: the session facts and the editing mode share the
    // first, so a short frame never has to choose between them, and the
    // second stays free. `auto`, since the default mode is not shown.
    let mut state = crate::tui::state::TuiState::new(status());
    state.status.execution_mode = crate::mode::ExecutionMode::Auto;
    let input = InputEditor::new();
    for height in [8, 3] {
        let mut terminal = Terminal::new(TestBackend::new(60, height)).unwrap();
        terminal
            .draw(|frame| view(&mut state, &input, frame))
            .unwrap();
        let buf = terminal.backend().buffer();
        let width = buf.area.width as usize;
        let rows: Vec<String> = buf
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect();
        let [.., footer, last] = rows.as_slice() else {
            panic!("two footer rows: {rows:?}");
        };
        assert!(
            footer.contains("mock") && footer.contains("auto"),
            "the first footer row carries both: {rows:?}"
        );
        assert!(
            last.trim().is_empty(),
            "the second footer row is free: {rows:?}"
        );
    }
}

#[test]
fn the_auto_acceptance_line_renders_above_the_prompt_then_leaves() {
    // The redesign in one frame: an auto-mode acceptance is one row above
    // the input box (not a stack of `Auto-accepted:` banner messages held
    // for the whole turn), the banner floats above the note's row rather
    // than over it, and the note leaves once its timeout has passed while
    // the banner stays.
    let mut state = crate::tui::state::TuiState::new(status());
    state.note_auto_accepted("run `sh -c make check`".into());
    state.notify("switched to auto mode");
    let input = InputEditor::new();

    let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rows: Vec<String> = {
        let buf = terminal.backend().buffer();
        let width = buf.area.width as usize;
        buf.content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    };
    let note_row = rows
        .iter()
        .position(|r| r.contains("auto: run `sh -c make check`"))
        .expect("the acceptance note is visible");
    let banner_row = rows
        .iter()
        .position(|r| r.contains("Switched to auto mode"))
        .expect("the banner is visible");
    let input_row = rows
        .iter()
        .position(|r| r.contains('─'))
        .expect("the input box's top rule");
    assert!(
        banner_row < note_row && note_row < input_row,
        "banner above the note, note above the input box: {rows:?}"
    );
    // Adjacent rows in near-identical yellow read as one wall of chrome;
    // the note's own color is what keeps it legible as a different kind
    // of line from the banner above it.
    let buf = terminal.backend().buffer();
    let width = buf.area.width as usize;
    let note_fg = buf.content()[note_row * width + "auto: ".len()].fg;
    assert_eq!(
        note_fg,
        Color::Blue,
        "the acceptance note must not share the banner's alarm color"
    );

    // Back-date the note past its timeout, the way a long tool call would,
    // and redraw: the note leaves, the banner stays.
    let stale = Instant::now().checked_sub(Duration::from_secs(3));
    if let Some(note) = &mut state.auto_accepted {
        note.at = stale.expect("a timeout-sized step back fits an Instant");
    }
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        !rendered.contains("auto: run"),
        "an expired note does not render: {rendered}"
    );
    assert!(
        rendered.contains("Switched to auto mode"),
        "the banner outlives the note: {rendered}"
    );
}

#[test]
fn a_pending_message_floats_above_the_input_box_without_hiding_the_prompt() {
    // notify() is the one path every command result, login update, and
    // inline error goes through; this pins that it actually lands where
    // a busy screen cannot bury it, not just in the transcript -- and
    // that it does so without displacing whatever the user was typing,
    // the same way the completion popup overlays rather than replaces.
    let mut state = crate::tui::state::TuiState::new(status());
    state.notify("stored a credential for Anthropic.\nRestart to use it.");
    let mut input = InputEditor::new();
    for ch in "unsent draft".chars() {
        input.handle(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(ch),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ));
    }

    let backend = TestBackend::new(40, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("Stored a credential for Anthropic."),
        "{rendered}"
    );
    assert!(rendered.contains("Restart to use it."), "{rendered}");
    assert!(
        rendered.contains("unsent draft"),
        "the prompt stays visible and editable underneath the banner: {rendered}"
    );
}

#[test]
fn a_notice_reads_as_chat_and_an_error_as_a_red_banner() {
    // A routine result sits in the transcript down the tool-output gutter;
    // an error is the one message held above the prompt, in red.
    let mut state = crate::tui::state::TuiState::new(status());
    state.notify("routine update");
    state.notify_error("something broke");
    let input = InputEditor::new();

    let backend = TestBackend::new(40, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let buf = terminal.backend().buffer();
    let width = buf.area.width as usize;
    let rows: Vec<String> = buf
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect();
    let info_row = rows
        .iter()
        .position(|row| row.starts_with("  • Routine update"))
        .expect("the notice is in the transcript, with its glyph");
    let error_row = rows
        .iter()
        .position(|row| row.contains("Something broke"))
        .expect("the error is visible");

    let fg_at = |row: usize, col: usize| buf.content()[row * width + col].fg;
    assert_eq!(
        fg_at(info_row, 4),
        Color::Gray,
        "a notice is secondary text"
    );
    assert_eq!(
        fg_at(error_row, 0),
        Color::Red,
        "an error must not read like ordinary chrome"
    );
}

/// Every row of the frame, top to bottom.
fn frame_rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let buf = terminal.backend().buffer();
    buf.content()
        .chunks(buf.area.width as usize)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn a_click_on_a_section_unfolds_it_and_a_second_folds_it() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.transcript.push(Item::User("hi".into()));
    state.notify("Usage Dashboard\nInput Tokens: 100\nOutput Tokens: 200\na\nb\nc\nd");
    let input = InputEditor::new();
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rows = frame_rows(&terminal);
    let header = rows
        .iter()
        .position(|row| row.contains("▸ • Usage Dashboard"))
        .expect("the notice opens folded") as u16;
    let user_row = rows.iter().position(|row| row.contains("hi")).unwrap() as u16;
    assert!(!state.toggle_fold_at(user_row), "a prompt does not fold");

    assert!(state.toggle_fold_at(header));
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rows = frame_rows(&terminal);
    assert!(
        rows.iter().any(|row| row.contains("│ Input Tokens: 100")),
        "unfolded: {rows:#?}"
    );

    let body = rows
        .iter()
        .position(|row| row.contains("│ Output Tokens: 200"))
        .unwrap() as u16;
    assert!(
        state.toggle_fold_at(body),
        "any row of the section folds it"
    );
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    assert!(
        frame_rows(&terminal)
            .iter()
            .any(|row| row.contains("▸ • Usage Dashboard")),
        "folded again"
    );
}

#[test]
fn a_selected_section_is_marked_and_scrolled_into_sight() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.notify("the section");
    for n in 0..30 {
        state.transcript.push(Item::User(format!("message {n}")));
    }
    state.move_section_selection(-1);
    let input = InputEditor::new();
    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rows = frame_rows(&terminal);
    let header = rows
        .iter()
        .position(|row| row.contains("The section"))
        .unwrap_or_else(|| panic!("scrolled to the selection: {rows:#?}"));
    let buf = terminal.backend().buffer();
    let cell = |col: usize| &buf.content()[header * buf.area.width as usize + col];
    assert_eq!(
        cell(0).bg,
        crate::tui::theme::selected().bg.unwrap(),
        "the selected row is highlighted"
    );
    assert_eq!(cell(4).fg, Color::Gray, "its text keeps its own colour");
    assert!(
        !state.reveal_section,
        "revealed once, then left to the user"
    );
}

#[test]
fn reveal_scroll_moves_only_as_far_as_the_row_needs() {
    // A ten-row view sitting five rows up from the bottom shows rows 6-15.
    assert_eq!(reveal_scroll(5, 10, 10), 5, "already in sight");
    assert_eq!(
        reveal_scroll(5, 30, 10),
        20,
        "above: it lands on the top row"
    );
    assert_eq!(
        reveal_scroll(5, 3, 10),
        2,
        "below: it lands on the bottom row"
    );
}

#[test]
fn a_click_on_the_error_banner_does_not_reach_the_section_behind_it() {
    let mut state = crate::tui::state::TuiState::new(status());
    state
        .transcript
        .push(Item::User("first\nsecond\nthird".into()));
    state.notify("Usage Dashboard\n1\n2\n3\n4\n5\n6");
    state.notify_error("something broke");
    let input = InputEditor::new();
    // Tall enough that the folded notice sits at the bottom of the
    // transcript, under the two banner rows.
    let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rows = frame_rows(&terminal);
    let banner: Vec<u16> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.contains("Something broke") || row.contains("Esc to dismiss"))
        .map(|(index, _)| index as u16)
        .collect();
    assert_eq!(banner.len(), 2, "the error and its hint: {rows:#?}");
    for row in banner {
        assert!(!state.toggle_fold_at(row), "row {row}: {rows:#?}");
    }
}

#[test]
fn a_folded_notice_shows_its_first_line_and_how_many_more() {
    let text = item_text_with(
        &Item::Notice {
            text: "Usage Dashboard\nInput Tokens: 100\nOutput Tokens: 200".into(),
            collapsed: true,
        },
        false,
    )
    .to_string();
    assert_eq!(text, "▸ • Usage Dashboard · +2 lines");
}

#[test]
fn an_overflowing_banner_says_how_many_lines_are_hidden() {
    let mut state = crate::tui::state::TuiState::new(status());
    for i in 0..8 {
        state.notify_error(format!("line {i}"));
    }
    let input = InputEditor::new();

    // Short enough that eight one-line notices cannot all fit.
    let backend = TestBackend::new(40, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("more"),
        "an overflowing banner must say lines are hidden above it, not just cut them: \
         {rendered}"
    );
    assert!(
        rendered.contains("Line 7"),
        "the newest line is what stays visible: {rendered}"
    );
}

#[test]
fn a_long_held_error_says_how_long_it_has_waited() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.notify_error("could not store credential: keychain locked");
    // Back-date it well past the plain-notice timeout: a held error has
    // no timeout of its own, so this is purely about what the hint says,
    // not about anything expiring.
    state.pending_messages[0].at = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(125))
        .unwrap();
    let input = InputEditor::new();

    let backend = TestBackend::new(50, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("held 2m"),
        "a notice that has sat for two minutes must not look freshly posted: {rendered}"
    );
}

#[test]
fn login_provider_completion_popup_renders_above_the_input_box() {
    let mut state = crate::tui::state::TuiState::new(status());
    let mut input = InputEditor::new();
    for ch in "/login ".chars() {
        input.handle(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(ch),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ));
    }

    let backend = TestBackend::new(40, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(
        rendered.contains("anthropic"),
        "provider completion menu shows anthropic: {rendered}"
    );
    assert!(
        rendered.contains("zai"),
        "provider completion menu shows zai: {rendered}"
    );
}

#[test]
fn command_completion_descriptions_start_in_one_column() {
    let mut state = crate::tui::state::TuiState::new(status());
    let mut input = InputEditor::new();
    input.handle(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('/'),
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));

    let backend = TestBackend::new(100, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let is_rule = |r: &String| r.contains('─');
    let bottom = rows
        .iter()
        .rposition(is_rule)
        .expect("the input box's bottom rule");
    let rule = rows[..bottom]
        .iter()
        .rposition(is_rule)
        .expect("the input box's top rule");
    // The menu is the run of `/` rows just above the input box; the welcome
    // screen above it has `/` rows of its own.
    let columns: Vec<usize> = rows[..rule]
        .iter()
        .rev()
        .take_while(|row| row.starts_with('/'))
        .map(|row| {
            let name_end = row.find(' ').unwrap();
            name_end + row[name_end..].find(|c: char| c != ' ').unwrap()
        })
        .collect();
    assert!(columns.len() > 1, "the menu lists several commands");
    assert!(
        columns.windows(2).all(|pair| pair[0] == pair[1]),
        "descriptions start at {columns:?}"
    );
}

#[test]
fn the_selected_completion_keeps_its_colours_on_the_highlight() {
    let mut state = crate::tui::state::TuiState::new(status());
    let mut input = InputEditor::new();
    input.handle(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('/'),
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let buf = terminal.backend().buffer();
    let width = buf.area.width as usize;
    let highlighted: Vec<usize> = (0..buf.area.height as usize)
        .filter(|row| buf.content()[row * width].bg == crate::tui::theme::selected().bg.unwrap())
        .collect();
    let [row] = highlighted.as_slice() else {
        panic!("one highlighted row: {highlighted:?}");
    };
    assert_eq!(buf.content()[row * width].symbol(), "/");
    assert_eq!(
        buf.content()[row * width].fg,
        Color::Blue,
        "the name keeps the accent"
    );
}

#[test]
fn a_prompt_and_a_code_block_each_sit_on_a_band_to_the_window_edge() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.transcript.push(Item::User("hi".into()));
    state
        .transcript
        .push(Item::Assistant("```rust\nlet x = 1;\n```".into()));
    let input = InputEditor::new();
    let mut terminal = Terminal::new(TestBackend::new(40, 16)).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();
    let rows = frame_rows(&terminal);
    let buf = terminal.backend().buffer();
    let last_bg = |needle: &str| {
        let row = rows
            .iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("{needle}: {rows:#?}"));
        buf.content()[(row + 1) * buf.area.width as usize - 1].bg
    };
    assert_eq!(last_bg("hi"), crate::tui::theme::prompt().bg.unwrap());
    assert_eq!(
        last_bg("let x = 1;"),
        crate::tui::theme::code_block().bg.unwrap()
    );
}

#[test]
fn a_provider_picker_renders_every_choice() {
    let mut state = crate::tui::state::TuiState::new(status());
    state.pending_picker = Some(crate::tui::state::PickerDisplay {
        selected: 0,
        stage: crate::tui::state::PickerStage::Providers {
            profiles: PROFILES.iter().collect(),
        },
    });
    let input = InputEditor::new();

    // Tall enough for a title row plus every registry entry, however many
    // that grows to, plus the status line and input box borders around it.
    let backend = TestBackend::new(40, PROFILES.len() as u16 + 5);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    // The list floats above the prompt; every provider label is in it.
    for profile in PROFILES {
        assert!(rendered.contains(profile.label), "{rendered}");
    }
}

#[test]
fn a_model_picker_renders_the_chosen_providers_models() {
    let profile = &PROFILES[0];
    let mut state = crate::tui::state::TuiState::new(status());
    state.pending_picker = Some(crate::tui::state::PickerDisplay {
        selected: 0,
        stage: crate::tui::state::PickerStage::Models {
            profile,
            dynamic_models: None,
        },
    });
    let input = InputEditor::new();

    // Tall enough for the floating popup to show every model above the prompt.
    let backend = TestBackend::new(40, profile.models.len() as u16 + 5);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    for model in profile.models {
        assert!(rendered.contains(model.name), "{rendered}");
    }
}

#[test]
fn a_model_picker_renders_live_copilot_models_with_their_context_window() {
    // The dynamic path is what GitHub Copilot actually uses: `/model`
    // fetches the account's real catalog online, and each row shows the
    // model's friendly name with its context window -- not the bare id
    // the chat endpoint wants, which lives only in the selection.
    let profile = ProviderId::GithubCopilot.profile();
    let dynamic = vec![
        provider::CopilotModel {
            id: "gpt-4o".into(),
            name: Some("GPT-4o".into()),
            multiplier: Some(0.0),
            max_context_window_tokens: Some(128_000),
            reasoning_effort: None,
        },
        provider::CopilotModel {
            id: "claude-opus-4-6".into(),
            name: None,
            multiplier: Some(3.0),
            max_context_window_tokens: Some(200_000),
            reasoning_effort: None,
        },
    ];
    let mut state = crate::tui::state::TuiState::new(status());
    state.pending_picker = Some(crate::tui::state::PickerDisplay {
        selected: 0,
        stage: crate::tui::state::PickerStage::Models {
            profile,
            dynamic_models: Some(dynamic),
        },
    });
    let input = InputEditor::new();

    let backend = TestBackend::new(48, 8);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    // A named model shows its friendly name plus its context window.
    assert!(rendered.contains("GPT-4o (128K)"), "{rendered}");
    // A model the API sent no name for falls back to its id.
    assert!(rendered.contains("claude-opus-4-6 (200K)"), "{rendered}");
}

#[test]
fn picker_window_keeps_the_selection_visible_as_it_scrolls() {
    // 44 models (the live Copilot catalog) in a 19-row window. The
    // selection starts at the top of the first page, then sticks to the
    // bottom of the window once it scrolls past it -- never off-screen,
    // which is the "Down moves a highlight no one can see" bug.
    assert_eq!(picker_window_start(0, 44, 19), 0);
    assert_eq!(picker_window_start(18, 44, 19), 0, "still on page one");
    assert_eq!(
        picker_window_start(19, 44, 19),
        1,
        "scrolls one as 19 reaches the edge"
    );
    assert_eq!(
        picker_window_start(43, 44, 19),
        25,
        "pinned to the last page"
    );
    // The selected row is always within [start, start + window).
    for sel in 0..44 {
        let start = picker_window_start(sel, 44, 19);
        assert!(
            start <= sel && sel < start + 19,
            "sel {sel} scrolled off: start {start}"
        );
    }
}

#[test]
fn picker_window_starts_at_zero_when_everything_fits() {
    // Fewer rows than the window: no scrolling, start pinned to 0 so a short
    // provider list is not pushed down artificially.
    assert_eq!(picker_window_start(0, 3, 10), 0);
    assert_eq!(picker_window_start(2, 3, 10), 0);
}

#[test]
fn picker_matching_filters_case_insensitively_on_name_or_id() {
    // The filter narrows the list the selection moves through: an empty query
    // keeps every row, a substring matches the display name or the id (so
    // `gpt-4o` finds models whose id carries it even if the name is
    // prettified), and matching is case-insensitive. Indices are positions
    // in the full stage list, which is what confirmation resolves.
    use crate::tui::state::{PickerDisplay, PickerStage};
    let dynamic = vec![
        provider::CopilotModel {
            id: "gpt-4o".into(),
            name: Some("GPT-4o".into()),
            multiplier: None,
            max_context_window_tokens: None,
            reasoning_effort: None,
        },
        provider::CopilotModel {
            id: "gpt-4o-mini".into(),
            name: Some("GPT-4o mini".into()),
            multiplier: None,
            max_context_window_tokens: None,
            reasoning_effort: None,
        },
        provider::CopilotModel {
            id: "claude-sonnet-4.6".into(),
            name: Some("Claude Sonnet 4.6".into()),
            multiplier: None,
            max_context_window_tokens: None,
            reasoning_effort: None,
        },
    ];
    let profile = ProviderId::GithubCopilot.profile();
    let picker = PickerDisplay {
        selected: 0,
        stage: PickerStage::Models {
            profile,
            dynamic_models: Some(dynamic),
        },
    };
    assert_eq!(picker.matching(""), vec![0, 1, 2]);
    assert_eq!(
        picker.matching("sonnet"),
        vec![2],
        "matches the display name"
    );
    assert_eq!(picker.matching("GPT"), vec![0, 1], "case-insensitive");
    assert_eq!(picker.matching("gpt-4o"), vec![0, 1], "matches the id too");
    assert!(picker.matching("zzz").is_empty(), "a miss matches nothing");
}

#[test]
fn a_finished_tools_body_is_hidden_until_expanded() {
    let view = ToolView {
        call: CallId::new("c".into()),
        name: "read".into(),
        args_summary: "/a".into(),
        status: ToolStatus::Done,
        body: Some("secret body".into()),
        collapsed: true,
        result_note: None,
    };
    let text = item_text_with(&Item::Tool(view), false).to_string();
    assert!(!text.contains("secret body"), "collapsed hides the body");

    let mut expanded = ToolView {
        collapsed: false,
        result_note: None,
        ..ToolView {
            call: CallId::new("c".into()),
            name: "read".into(),
            args_summary: "/a".into(),
            status: ToolStatus::Done,
            body: Some("secret body".into()),
            collapsed: true,
            result_note: None,
        }
    };
    expanded.collapsed = false;
    let text = item_text_with(&Item::Tool(expanded), false).to_string();
    assert!(text.contains("secret body"), "expanded shows the body");
}

#[test]
fn a_collapsed_tool_with_a_body_hints_at_ctrl_o() {
    let hidden = ToolView {
        call: CallId::new("c".into()),
        name: "read".into(),
        args_summary: "/a".into(),
        status: ToolStatus::Done,
        body: Some("secret body".into()),
        collapsed: true,
        result_note: None,
    };
    assert!(
        item_text_with(&Item::Tool(hidden), false)
            .to_string()
            .contains(FOLD_CLOSED),
        "a collapsed body with nothing to say so is undiscoverable"
    );

    let expanded = ToolView {
        collapsed: false,
        result_note: None,
        ..ToolView {
            call: CallId::new("c".into()),
            name: "read".into(),
            args_summary: "/a".into(),
            status: ToolStatus::Done,
            body: Some("secret body".into()),
            collapsed: true,
            result_note: None,
        }
    };
    assert!(
        !item_text_with(&Item::Tool(expanded), false)
            .to_string()
            .contains(FOLD_CLOSED),
        "nothing is hidden once expanded, so the hint has nothing to point at"
    );
    assert!(
        item_text_with(
            &Item::Tool(ToolView {
                collapsed: false,
                ..ToolView {
                    call: CallId::new("c".into()),
                    name: "read".into(),
                    args_summary: "/a".into(),
                    status: ToolStatus::Done,
                    body: Some("secret body".into()),
                    collapsed: true,
                    result_note: None,
                }
            }),
            false
        )
        .to_string()
        .starts_with(FOLD_OPEN),
        "an open section says it can be folded again"
    );

    let no_body = ToolView {
        call: CallId::new("c".into()),
        name: "read".into(),
        args_summary: "/a".into(),
        status: ToolStatus::Running,
        body: None,
        collapsed: true,
        result_note: None,
    };
    assert!(
        !item_text_with(&Item::Tool(no_body), false)
            .to_string()
            .contains(FOLD_CLOSED),
        "there is nothing behind a still-running call to point at either"
    );
}

#[test]
fn a_timed_out_tool_reads_as_a_failure_not_as_running() {
    let running = ToolView {
        call: CallId::new("c".into()),
        name: "shell".into(),
        args_summary: "sleep 30".into(),
        status: ToolStatus::Running,
        body: None,
        collapsed: true,
        result_note: None,
    };
    let timed_out = ToolView {
        status: ToolStatus::TimedOut,
        ..ToolView {
            call: CallId::new("c".into()),
            name: "shell".into(),
            args_summary: "sleep 30".into(),
            status: ToolStatus::Running,
            body: None,
            collapsed: true,
            result_note: None,
        }
    };
    // Past the fold mark that leads every tool row.
    let running_style = item_text_with(&Item::Tool(running), false).lines[0].spans[1].style;
    let timed_out_style = item_text_with(&Item::Tool(timed_out), false).lines[0].spans[1].style;
    assert_eq!(running_style.fg, Some(Color::Yellow));
    assert_eq!(
        timed_out_style.fg,
        Some(Color::Red),
        "a timeout is a failure, not a still-running call that happens to share its color"
    );
}

#[test]
fn an_error_item_renders_red() {
    let text = item_text_with(&Item::Error("boom".into()), false);
    // The to_string loses style, so assert the text here and the style in
    // the span below. The two `let _ = ...` bindings that used to close this
    // test asserted nothing at all, despite a comment claiming an
    // end-to-end touch.
    assert!(text.to_string().contains("error: boom"));
    let style = text.lines[0].spans[0].style;
    assert_eq!(style.fg, Some(Color::Red), "an error must read as an error");
}

#[test]
fn a_long_model_line_is_wrapped_rather_than_clipped() {
    // **The bug that made the interface unusable for real replies.** Model
    // output is one long line per paragraph, and ratatui truncates what it
    // cannot fit, so on an 80-column terminal everything past the width was
    // invisible with nothing on screen to say so.
    let mut state = crate::tui::state::TuiState::new(status());
    let tail = "SENTINEL_AT_THE_END";
    reduce(
        &mut state,
        engine::UiEvent::TextDelta {
            text: format!("{} {tail}", "filler ".repeat(30)),
        },
    );

    let mut terminal = Terminal::new(TestBackend::new(40, 20)).expect("backend");
    let input = InputEditor::new();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .expect("draw");
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();

    assert!(
        rendered.contains(tail),
        "text past the terminal width was clipped:\n{rendered}"
    );
}

/// Draw one frame at `width` x `height` and return the buffer's symbols.
fn render(
    state: &mut crate::tui::state::TuiState,
    input: &InputEditor,
    size: (u16, u16),
) -> String {
    let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).expect("backend");
    terminal
        .draw(|frame| view(state, input, frame))
        .expect("draw");
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect()
}

#[test]
fn a_multi_line_buffer_renders_every_line_of_itself() {
    // The box is sized from the buffer, so a pasted block that renders only
    // its first line is indistinguishable from one that was truncated on the
    // way in, and the user sends what they cannot see.
    let mut state = crate::tui::state::TuiState::new(status());
    let mut input = InputEditor::new();
    input.insert_str("alpha\nbeta\ngamma");

    let rendered = render(&mut state, &input, (30, 12));
    for line in ["alpha", "beta", "gamma"] {
        assert!(rendered.contains(line), "{line} is missing:\n{rendered}");
    }
}

#[test]
fn scrolling_back_reveals_what_the_tail_view_hid() {
    // Tail-only is the state this replaces: everything above the fold was
    // unreachable for the whole session.
    let mut state = crate::tui::state::TuiState::new(status());
    for index in 0..40 {
        state
            .transcript
            .push(Item::Assistant(format!("line-number-{index}")));
    }

    let tail = render(&mut state, &InputEditor::new(), (30, 12));
    assert!(tail.contains("line-number-39"), "the tail is in view");
    assert!(
        !tail.contains("line-number-0 "),
        "the top is above the fold"
    );

    state.scroll_up = 100;
    let scrolled = render(&mut state, &InputEditor::new(), (30, 12));
    assert!(scrolled.contains("line-number-0"), "{scrolled}");
    // And the offset is clamped to what the content can support, so the
    // PageDowns it takes to get back match the PageUps that got here.
    assert!(
        state.scroll_up < 100,
        "an unclamped offset banks scroll nothing spends"
    );
}

#[test]
fn wrapped_height_counts_the_rows_a_long_line_takes() {
    // The scroll offset is computed from this. Using the *unwrapped* height
    // (what `Text::height` gives) under-counts, so tail-scroll stops short
    // and the newest output sits below the fold: the reply appears to end
    // mid-sentence.
    let text = Text::from("aaaa bbbb cccc dddd");
    assert_eq!(wrapped_height(&text, 100), 1, "it fits on one row");
    assert_eq!(wrapped_height(&text, 10), 2, "two words per row");
    assert!(
        wrapped_height(&Text::from("x".repeat(25)), 10) >= 3,
        "a single long word breaks inside itself"
    );
}

#[test]
fn a_tool_body_is_reachable_once_expanded() {
    // `collapsed` was set at construction and never cleared, so this branch
    // was dead code in the running app: a denial reason or error message
    // could not be read at all.
    let view = ToolView {
        call: CallId::new("toolu_1".into()),
        name: "shell".into(),
        args_summary: "cargo test".into(),
        status: ToolStatus::Denied,
        body: Some("a remembered rule denies this".into()),
        collapsed: true,
        result_note: None,
    };
    assert!(
        !tool_text_with(&view, false)
            .to_string()
            .contains("denies this"),
        "collapsed hides the body"
    );

    let expanded = ToolView {
        collapsed: false,
        result_note: None,
        ..view
    };
    assert!(
        tool_text_with(&expanded, false)
            .to_string()
            .contains("denies this"),
        "expanded must show why the call was refused"
    );
}

#[test]
fn an_effort_slider_renders_the_slider_track_and_selected_level() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let profile = provider::ProviderId::Anthropic.profile();
    let mut state = crate::tui::state::TuiState::new(status());
    state.pending_picker = Some(crate::tui::state::PickerDisplay {
        selected: 4,
        stage: crate::tui::state::PickerStage::Effort {
            profile,
            model: "claude-opus-4-8".into(),
            levels: vec![
                "off".into(),
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into(),
                "max".into(),
            ],
        },
    });
    let input = InputEditor::new();

    let backend = TestBackend::new(80, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();
    assert!(rendered.contains("Effort:"), "{rendered}");
    assert!(rendered.contains("xhigh"), "{rendered}");
    assert!(rendered.contains("claude-opus-4-8"), "{rendered}");
}

#[test]
fn a_session_picker_renders_active_session_summary_and_past_sessions() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut state = crate::tui::state::TuiState::new(status());
    state.session_id = "curr123".into();
    state.status.total_tokens = 2500;
    state
        .transcript
        .push(Item::User("first user request".into()));
    state.transcript.push(Item::Assistant("reply".into()));
    state.usage.push(journal::Usage {
        input: 1000,
        output: 1500,
        cache_read: 0,
        cache_write: 0,
    });

    let rows = vec![
        crate::tui::state::SessionRow {
            age: "10m ago".into(),
            id: "sess_past_1".into(),
            preview: "earlier work on login".into(),
        },
        crate::tui::state::SessionRow {
            age: "2d ago".into(),
            id: "sess_past_2".into(),
            preview: "benchmarks".into(),
        },
    ];
    state.pending_picker = Some(crate::tui::state::PickerDisplay {
        selected: 0,
        stage: crate::tui::state::PickerStage::Sessions { rows },
    });
    let input = InputEditor::new();

    let backend = TestBackend::new(80, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| view(&mut state, &input, frame))
        .unwrap();

    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol().to_string())
        .collect();

    // The active session summary is displayed in the header.
    assert!(
        rendered.contains("just now"),
        "renders active session age: {rendered}"
    );
    assert!(
        rendered.contains("1 turn"),
        "renders turn count: {rendered}"
    );
    assert!(
        rendered.contains("2500 tokens"),
        "renders total tokens: {rendered}"
    );
    assert!(
        rendered.contains("first user request"),
        "renders preview: {rendered}"
    );

    // Past sessions are listed below the header with their ages.
    assert!(
        !rendered.contains("sess_past_1") && !rendered.contains("curr123"),
        "sessions are shown by name, not id: {rendered}"
    );
    assert!(
        rendered.contains("10m ago"),
        "renders past session 1 age: {rendered}"
    );
    assert!(
        rendered.contains("earlier work on login"),
        "renders past session preview: {rendered}"
    );
    assert!(
        rendered.contains("benchmarks"),
        "renders past session 2: {rendered}"
    );
    assert!(
        rendered.contains("2d ago"),
        "renders past session 2 age: {rendered}"
    );
}

#[test]
fn wrap_prompt_soft_wraps_long_lines_and_places_cursor() {
    let text = "The quick brown fox jumps over the lazy dog";
    // Width 15: "The quick brown" (15), "fox jumps over" (14), "the lazy dog" (12)
    let (lines, cursor_row, cursor_col) = wrap_prompt(text, 0, 15);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "The quick brown");
    assert_eq!(lines[1], "fox jumps over");
    assert_eq!(lines[2], "the lazy dog");
    assert_eq!((cursor_row, cursor_col), (0, 0));

    // Cursor at end of buffer
    let (_, end_row, end_col) = wrap_prompt(text, text.len(), 15);
    assert_eq!((end_row, end_col), (2, 12));

    // Cursor in the middle ("brown" starts at byte 10 on row 0)
    let (_, mid_row, mid_col) = wrap_prompt(text, 10, 15);
    assert_eq!((mid_row, mid_col), (0, 10));

    // Cursor at start of second visual line ("fox" at byte 16)
    let (_, f_row, f_col) = wrap_prompt(text, 16, 15);
    assert_eq!((f_row, f_col), (1, 0));
}

#[test]
fn wrap_prompt_breaks_long_words_without_spaces() {
    let text = "abcdefghijklmnopqrstuvwxyz";
    let (lines, _, _) = wrap_prompt(text, 0, 10);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "abcdefghij");
    assert_eq!(lines[1], "klmnopqrst");
    assert_eq!(lines[2], "uvwxyz");

    // Cursor at byte 12 ('m')
    let (_, row, col) = wrap_prompt(text, 12, 10);
    assert_eq!((row, col), (1, 2));
}

#[test]
fn wrap_prompt_counts_a_wide_character_as_two_cells() {
    // At width 5 two CJK characters (4 cells) fill a row: a third would
    // need 6. Counted as one cell each, all three shared a row ratatui
    // then clipped, and the cursor sat half-way along the text.
    let text = "漢字漢字漢字";
    let (lines, row, col) = wrap_prompt(text, text.len(), 5);
    assert_eq!(lines, vec!["漢字", "漢字", "漢字"]);
    assert_eq!((row, col), (2, 4));
    let (_, row, col) = wrap_prompt(text, "漢".len(), 5);
    assert_eq!((row, col), (0, 2));
}

#[test]
fn wrap_prompt_preserves_newlines_and_trailing_empty_line() {
    let text = "first line\nsecond line\n";
    let (lines, row, col) = wrap_prompt(text, text.len(), 20);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "first line");
    assert_eq!(lines[1], "second line");
    assert_eq!(lines[2], "");
    assert_eq!((row, col), (2, 0));
}

#[test]
fn a_long_prompt_soft_wraps_in_the_input_box_without_clipping() {
    let mut state = crate::tui::state::TuiState::new(status());
    let mut input = InputEditor::new();
    let prompt = "This is a very long prompt that exceeds thirty columns and must soft wrap";
    input.insert_str(prompt);

    // Render at terminal width 30
    let rendered = render(&mut state, &input, (30, 12));
    assert!(
        rendered.contains("This is a very"),
        "first line of prompt rendered:\n{rendered}"
    );
    assert!(
        rendered.contains("soft wrap"),
        "tail of long prompt is visible (not clipped):\n{rendered}"
    );
}

fn tool(status: ToolStatus, body: Option<&str>) -> Item {
    Item::Tool(ToolView {
        call: CallId::new("c".into()),
        name: "shell".into(),
        args_summary: "cargo test".into(),
        status,
        body: body.map(str::to_string),
        collapsed: true,
        result_note: None,
    })
}

#[test]
fn a_tool_row_carries_a_word_only_where_its_glyph_is_ambiguous() {
    // `✓ shell cargo test done` said done twice. A refusal keeps its word,
    // since it shares `✗` with a failure and is one the user acted on.
    let done = item_text_with(&tool(ToolStatus::Done, None), false).to_string();
    assert_eq!(done, "  ✓ shell cargo test");
    let denied = item_text_with(&tool(ToolStatus::Denied, None), false).to_string();
    assert!(denied.ends_with("denied"), "{denied}");
}

#[test]
fn a_collapsed_failure_shows_its_first_error_line() {
    // The line a developer opens the pager for, without opening it.
    let failed = tool(
        ToolStatus::Failed,
        Some("\ntest parse_empty ... FAILED\n[exit status 101]"),
    );
    let lines = item_text_with(&failed, false).lines;
    assert_eq!(lines.len(), 2, "the row, then one line of why");
    assert!(lines[1].to_string().contains("test parse_empty ... FAILED"));
    assert!(!lines[1].to_string().contains("exit status"));
}

#[test]
fn consecutive_tool_calls_are_one_block_and_text_keeps_its_spacing() {
    // A blank row between every call spent half the screen on spacing; the
    // gap between a reply and the calls around it is what separates turns.
    let transcript = vec![
        Item::Assistant("checking".into()),
        tool(ToolStatus::Done, None),
        tool(ToolStatus::Done, None),
        Item::Assistant("done".into()),
    ];
    let rows: Vec<String> = transcript_text(&transcript, false)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        rows,
        [
            "checking",
            "",
            "  ✓ shell cargo test",
            "  ✓ shell cargo test",
            "",
            "done"
        ]
    );
}

#[test]
fn an_edit_diff_opens_on_the_hunk_not_on_the_confirmation() {
    // "Successfully replaced in <path>:" repeats the row above it.
    let edit = Item::Tool(ToolView {
        call: CallId::new("c".into()),
        name: EDIT_TOOL.into(),
        args_summary: "src/a.rs".into(),
        status: ToolStatus::Done,
        body: Some("Successfully replaced in src/a.rs:\n@@ -1 +1 @@\n-old\n+new".into()),
        collapsed: false,
        result_note: None,
    });
    let rendered = item_text_with(&edit, false).to_string();
    assert!(!rendered.contains("Successfully replaced"), "{rendered}");
    assert!(rendered.contains("@@ -1 +1 @@"), "{rendered}");
}

#[test]
fn a_failed_command_reads_as_one_with_its_code_and_error_line() {
    // `[exit status 1]` under an `Ok` outcome rendered as a green, folded
    // `✓`: the failure was invisible until opened.
    let mut state = crate::tui::state::TuiState::new(status());
    let call = CallId::new("c".into());
    for event in [
        engine::UiEvent::ToolStarted {
            call: call.clone(),
            name: "shell".into(),
            args: serde_json::json!({"command": "pytest -q"}),
        },
        engine::UiEvent::ToolFinished {
            call,
            outcome: journal::Outcome::Ok {
                content: "F.\n=== FAILURES ===\nE   AssertionError: got 99\n1 failed in 2s\n[exit status 1]"
                    .into(),
            },
        },
    ] {
        reduce(&mut state, event);
    }
    let lines = item_text_with(&state.transcript[0], false).lines;
    let row = &lines[0];
    assert!(
        row.to_string().starts_with("▸ ✗ shell pytest -q · exit 1"),
        "{row}"
    );
    assert_eq!(row.spans[1].style, theme::error(), "the failure glyph");
    assert_eq!(lines.len(), 2, "the row, then the line that says why");
    assert_eq!(
        lines[1].to_string(),
        format!("{FOLD_NONE}{BODY_GUTTER}E   AssertionError: got 99"),
        "the marked error line, not the first line of output"
    );
}

#[test]
fn an_edit_diff_numbers_its_lines_and_drops_the_file_header() {
    let edit = Item::Tool(ToolView {
        call: CallId::new("c".into()),
        name: EDIT_TOOL.into(),
        args_summary: "server.py".into(),
        status: ToolStatus::Done,
        body: Some(
            "--- a/server.py\n+++ b/server.py\n@@ -9,3 +9,3 @@\n  keep\n--- sql comment\n+ new\n  tail"
                .into(),
        ),
        collapsed: false,
        result_note: None,
    });
    let rows: Vec<String> = item_text_with(&edit, false)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    // Removed lines count on the old side, added and context lines on the
    // new; a removed line that starts `--` is still a line, not a header.
    assert_eq!(
        rows[1..],
        [
            "  │ @@ -9,3 +9,3 @@",
            "  │  9   keep",
            "  │ 10 --- sql comment",
            "  │ 10 + new",
            "  │ 11   tail",
        ]
    );
    let pager = item_text_with(&edit, true).to_string();
    assert!(
        pager.contains("+++ b/server.py"),
        "the pager keeps it: {pager}"
    );
}

#[test]
fn a_finished_turn_closes_on_one_line_of_what_it_took() {
    let summary = Item::TurnSummary(crate::tui::state::TurnSummary {
        downloaded: 1_840,
        edits: 1,
        elapsed: std::time::Duration::from_secs(34),
        failed_commands: 2,
        finished: true,
        uploaded: 101_800,
    });
    let line = &item_text_with(&summary, false).lines[0];
    assert_eq!(
        line.to_string(),
        "done in 34s · ↑101.8k ↓1.8k · 1 edit · 2 failed commands"
    );
    let failed = line.spans.last().expect("a span");
    assert_eq!(
        failed.style,
        theme::error(),
        "the one fact that asks for something"
    );
}

#[test]
fn a_reply_opening_on_blank_lines_keeps_the_one_row_rhythm() {
    // The delta began `\n\n`, which drew three blank rows above the reply.
    let transcript = vec![
        tool(ToolStatus::Done, None),
        Item::Assistant("\n\n".into()),
        tool(ToolStatus::Done, None),
        Item::Assistant("\n\nFixed it.\n\n".into()),
    ];
    let rows: Vec<String> = transcript_text(&transcript, false)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        rows,
        [
            "  ✓ shell cargo test",
            "  ✓ shell cargo test",
            "",
            "Fixed it."
        ]
    );
}

#[test]
fn a_permission_question_shows_the_command_in_the_code_style() {
    let line = prompt_question_line("run `pip install x`");
    assert_eq!(line.to_string(), "summer: run pip install x");
    assert_eq!(line.spans[0].style.fg, Some(Color::Yellow), "the marker");
    assert_eq!(line.spans[1].style, Style::new(), "the verb is plain");
    assert_eq!(line.spans[2].style, theme::code(), "the command");
}
