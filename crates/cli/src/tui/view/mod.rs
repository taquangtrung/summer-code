//! View state -> ratatui widgets.
//!
//! [`view`] renders the fullscreen frame each redraw in the Claude Code / Pi
//! shape: the transcript fills the window above an input box bounded by top and
//! bottom rules, with a two-line status footer (the statusline, then the
//! editing mode) pinned to the very bottom. [`transcript_text`] stitches
//! [`transcript_text_expanded`] (the pager's rendering) share [`item_text_with`],
//! which renders one [`Item`] with or without forced expansion.
//!
//! Snapshot-tested against ratatui's `TestBackend`: the terminal is untestable,
//! so the one pure function that turns state into pixels is what gets the test.

use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::input::{CompletionKind, EditMode, InputEditor};
use crate::tui::markdown::{
    RULE, TAB_AS_SPACES, highlight_diff_line, render_markdown_cached, render_markdown_live,
};
use crate::tui::state::{
    Item, PickerStage, PlanDisplay, PlanProgress, SecretInput, ToolStatus, ToolView, TuiState,
    format_age, truncate,
};

// ========================================================================
// Constants
// ========================================================================

/// Maximum characters to show in the active session's preview string in the picker.
const ACTIVE_SESSION_PREVIEW_LIMIT: usize = 40;

/// The tallest the input box's content area grows before it scrolls internally.
///
/// A pasted stack trace is fifty lines, and an input box that grew to fit it
/// would leave no transcript to paste it *about*. Past this the box shows the
/// window ending at the cursor.
const MAX_INPUT_ROWS: u16 = 10;

/// The tallest the floating message banner grows before it clips. Generous
/// enough for a typical `/policy` or `/status` dump; past this the oldest
/// visible lines scroll out of the banner, though they stay in
/// `pending_messages` until `/clear`.
const MAX_MESSAGE_ROWS: u16 = 15;

/// The most diff lines a permission prompt draws under its question. The
/// options sit below the diff, so an uncapped diff for a new thousand-line file
/// would push the question itself off the top of the transcript.
const MAX_PROMPT_DIFF_LINES: usize = 30;

/// The most body lines a tool item shows in the transcript. The rest are a
/// count and a pointer to the Ctrl+O pager, which shows them all.
const MAX_INLINE_BODY_LINES: usize = 20;

/// How full, as a share of the compaction point, the context gets before the
/// transcript warns about it.
const CONTEXT_WARNING_PERCENT: u64 = 80;

const PERCENT: u64 = 100;

/// The keys the welcome screen names, two rows of four: the ones a first
/// session needs, not the cheat sheet `?` shows.
const WELCOME_TIPS: &[&[(&str, &str)]] = &[
    &[
        ("/help", "commands"),
        ("?", "shortcuts"),
        ("@", "attach a file"),
        ("!", "run a shell command"),
    ],
    &[
        ("Shift+Tab", "mode"),
        ("Ctrl+R", "history"),
        ("Ctrl+O", "details"),
        ("Ctrl+G", "edit in $EDITOR"),
    ],
];

/// The tool whose results are diffs, and which the transcript shows unfolded.
pub(crate) const EDIT_TOOL: &str = "edit";

// ========================================================================
// Data Structures
// ========================================================================

/// Where each region of the frame sits.
///
/// One function computes it so the render and the scroll clamp cannot disagree
/// about how tall the transcript is, which is the sort of drift that shows up as
/// a viewport that scrolls one row short.
struct Areas {
    input: Rect,
    status: Rect,
    transcript: Rect,
}

// ========================================================================
// Functions
// ========================================================================

/// Render the fullscreen frame in the Claude Code / Pi shape: the transcript
/// fills the window above a bordered input box, with a two-line status footer
/// (the statusline, then the editing mode) pinned to the very bottom. The
/// input box holds the editable prompt, a working indicator while a turn
/// streams, or a permission prompt while one is pending.
///
/// Takes the state mutably for one reason: it clamps `scroll_up` against the
/// content height, which is known only here, after wrapping. Doing it in the
/// driver would mean laying the frame out and wrapping the whole transcript
/// twice per keystroke; leaving it unclamped means holding PageUp past the top
/// banks an offset that as many PageDowns have to spend before the view moves.
pub fn view(state: &mut TuiState, input: &InputEditor, frame: &mut Frame) {
    let area = frame.area();
    if area.height == 0 {
        return;
    }
    // The Ctrl+O detail pager is a full-screen overlay: it replaces the chat
    // layout entirely while it is up, so it never shares a redraw with the
    // input box or the status footer.
    if state.detail.is_some() {
        render_detail(state, area, frame);
        return;
    }
    let areas = Areas::of(area, input);

    if areas.transcript.height > 0 {
        let content = areas.transcript;
        let mut text = if state.transcript.is_empty() && !state.streaming {
            welcome_text(state, content)
        } else {
            transcript_text(&state.transcript, state.streaming)
        };
        if state.streaming {
            // The live progress line rides the tail of the conversation area,
            // the way Claude Code's spinner does, so "is this still working,
            // and for how long?" reads in the same place as the reply itself.
            let is_thinking = matches!(state.transcript.last(), Some(Item::Thinking { .. }));
            text.lines.push(progress_line(
                state.turn_started_at,
                state.turn_uploaded_tokens,
                state.turn_downloaded_tokens,
                is_thinking,
            ));
            // The plan under the spinner, as Claude Code pins its todo list:
            // where a long turn is, without scrolling back to the last `plan`
            // call to find out.
            if let Some(plan) = &state.plan {
                text.lines.extend(plan_lines(plan));
            }
        }
        // What is waiting to be sent, so a queued message reads as waiting
        // rather than as one that vanished on Enter.
        for queued in &state.queued {
            let first_line = queued.lines().next().unwrap_or_default();
            text.lines.push(Line::from(Span::styled(
                format!("queued: {first_line}"),
                Style::new()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            )));
        }
        if let Some(warning) = context_warning(state) {
            text.lines.push(warning);
        }
        if let Some(prompt) = &state.pending_prompt {
            // Print the question right below the current conversation during reasoning/turns
            text.lines.push(Line::from(Span::styled(
                format!("summer: {}", prompt.description),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )));
            if let Some(diff) = &prompt.diff {
                text.lines.extend(prompt_diff_lines(diff));
            }
            let options = crate::tui::prompt::prompt_options(prompt.offer.as_deref());
            for (idx, (key_label, text_label)) in options.iter().enumerate() {
                let is_selected = idx == prompt.selected;
                if is_selected {
                    text.lines.push(Line::from(vec![
                        Span::styled(
                            "● ",
                            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("[{key_label}] "),
                            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            text_label.clone(),
                            Style::new().add_modifier(Modifier::BOLD),
                        ),
                    ]));
                } else {
                    text.lines.push(Line::from(vec![
                        Span::styled("○ ", Style::new().fg(Color::DarkGray)),
                        Span::styled(format!("[{key_label}] "), Style::new().fg(Color::DarkGray)),
                        Span::styled(text_label.clone(), Style::new().fg(Color::Gray)),
                    ]));
                }
            }
        }
        // **Wrapped, because ratatui truncates what it cannot fit.** Model output
        // is typically one long line per paragraph, so on an 80-column terminal
        // everything past column 78 was simply invisible, with nothing on screen
        // to say so. `trim: false` keeps leading indentation, which matters for
        // the code the agent is showing.
        let wrap = Wrap { trim: false };
        fit_rules(&mut text.lines, content.width);
        anchor_scroll(state, &text, content.width);
        // Only the lines that reach the screen are handed to ratatui, counted
        // up from the bottom. Wrapping the whole transcript every frame made
        // each streamed token cost as much as the session was long, and the
        // single scroll offset it needed overflowed `u16` in a long session.
        let window = tail_window(
            &text.lines,
            content.width,
            usize::from(content.height),
            state.scroll_up,
        );
        state.scroll_up = window.scroll_up;
        let visible = Text::from(text.lines.split_off(window.start));
        frame.render_widget(
            Paragraph::new(visible)
                .wrap(wrap)
                .scroll((window.scroll, 0)),
            content,
        );
        // Drawn before the overlays that float above the input box, so a
        // banner or acceptance note still wins the row.
        if window.scroll_up > 0 && content.height >= 2 {
            let row = Rect {
                y: content.y + content.height - 1,
                height: 1,
                ..content
            };
            frame.render_widget(Clear, row);
            frame.render_widget(Paragraph::new(scrolled_back_line(window.scroll_up)), row);
        }
    }

    render_completion_popup(input, area, areas.input, frame);
    // The acceptance line floats directly above the input box and the banner
    // floats above *it*, so the banner gives back the rows the line took:
    // drawn independently of each other, the two would land on the same row.
    let accepted_rows = u16::from(render_auto_accepted(state, area, areas.input, frame));
    render_pending_message(state, area, areas.input, accepted_rows, frame);
    render_picker_popup(state, input, area, areas.input, frame);

    render_input_box(state, input, areas.input, frame);

    if areas.status.height > 0 {
        frame.render_widget(state.statusline.render(&state.status), areas.status);
    }
}

/// Where the input box sits in a frame of `area`, from the same layout the
/// render uses, so a mouse event is placed against what is on screen.
pub(crate) fn input_area(area: Rect, input: &InputEditor) -> Rect {
    Areas::of(area, input).input
}

/// The Ctrl+O detail pager: the same [`transcript_text`] the live view renders,
/// but filling the whole window above a one-line footer, scrolled by an offset
/// vim motions own rather than follow-the-tail. Shares [`transcript_text`] and
/// [`wrapped_height`] with the live view so an item looks identical in both.
fn render_detail(state: &mut TuiState, area: Rect, frame: &mut Frame) {
    // The pager's rendering expands thinking and tool bodies whatever the
    // transcript's own toggles say; see `transcript_text_expanded`.
    let mut text = transcript_text_expanded(&state.transcript, state.streaming);
    fit_rules(&mut text.lines, area.width);
    let body_height = area.height.saturating_sub(1);
    let body = Rect {
        height: body_height,
        ..area
    };
    let footer = Rect {
        y: area.y + body_height,
        height: area.height - body_height,
        ..area
    };
    let line_count = wrapped_height(&text, area.width);
    let max = line_count.saturating_sub(body_height as usize);
    // Clamp here, where the wrapped height and viewport are known, so a motion
    // that overshoots (or content that shrank) never leaves the offset past the
    // end. The paragraph then starts at the line holding the offset, so the
    // scroll it is given is under one line's height whatever the offset.
    let detail = state
        .detail
        .as_mut()
        .expect("render_detail is only called with the pager open");
    detail.offset = detail.offset.min(max);
    let (start, scroll) = head_window(&text.lines, area.width, detail.offset);
    let text = Text::from(text.lines.split_off(start));
    let prefix = if detail.pending_g { "g" } else { "" };
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        body,
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("{prefix} detail  j/k Ctrl-D/U Ctrl-F/B gg/G  (Ctrl-O or q to exit)"),
            Style::new().fg(Color::DarkGray),
        ))),
        footer,
    );
}

// ========================================================================
// Areas Implementations
// ========================================================================

impl Areas {
    /// Lay the frame out bottom-up: a two-line status footer (the statusline,
    /// then the editing mode), a bordered input box above it, and the
    /// transcript filling whatever is left.
    fn of(area: Rect, input: &InputEditor) -> Self {
        // Two footer rows when the frame can spare them, one when it cannot:
        // six is the smallest frame that still holds a usable chat — one
        // transcript row, three input rows (two rules and a line), two status
        // rows. Below that the mode line is what goes, not the statusline or
        // the input box's rules: the row with the session facts on it is the
        // one the footer exists for.
        let status_height = if area.height >= 6 { 2 } else { 1 };
        // The prompt doubles as the picker's filter box, so its height is
        // the buffer's wrapped line count either way; the picker list floats above
        // it (see [`render_picker_popup`]), not inside the box. A pending
        // permission prompt renders inline in the transcript right below the
        // current conversation, so the input box keeps its normal size.
        let content_width = (area.width as usize).saturating_sub(2).max(1);
        let (visual_lines, _, _) = wrap_prompt(input.buffer(), input.cursor(), content_width);
        let input_rows = (visual_lines.len() as u16).clamp(1, MAX_INPUT_ROWS);
        // Plus two for the top and bottom rules.
        let input_height = (input_rows + 2).min(area.height.saturating_sub(status_height));
        let transcript_height = area.height.saturating_sub(status_height + input_height);

        Self {
            input: Rect {
                y: area.y + transcript_height,
                height: input_height,
                ..area
            },
            status: Rect {
                y: area.y + transcript_height + input_height,
                height: status_height,
                ..area
            },
            transcript: Rect {
                height: transcript_height,
                ..area
            },
        }
    }
}

/// Render the input box: the editable prompt with the live cursor, or a
/// working indicator while a turn streams. Only a top and bottom rule is drawn
/// (no side borders), so the box reads as an open band; the top rule separates
/// it from the transcript above. Below three rows there is no room for the
/// rules plus a content line, so they are dropped and content renders straight
/// into the area. A pending permission question during reasoning renders
/// directly in the transcript below the conversation.
fn render_input_box(state: &TuiState, input: &InputEditor, area: Rect, frame: &mut Frame) {
    let inner = if area.height >= 3 {
        // Dim rules, like Claude Code's, so the band frames the prompt without
        // competing with it.
        let rules = Block::new()
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_style(Style::new().fg(Color::DarkGray));
        let block = match input.edit_mode() {
            EditMode::Emacs => rules,
            EditMode::VimNormal => rules.title_top(Line::from(vec![Span::styled(
                " NORMAL ",
                Style::new()
                    .fg(Color::Black)
                    .bg(Color::Blue)
                    .add_modifier(Modifier::BOLD),
            )])),
            EditMode::VimInsert => rules.title_top(Line::from(vec![Span::styled(
                " INSERT ",
                Style::new()
                    .fg(Color::Black)
                    .bg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            )])),
        };
        let block = match input.search_label() {
            Some(label) => block.title_top(Line::from(Span::styled(
                format!(" {label} "),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ))),
            None => block,
        };
        frame.render_widget(block, area);
        area.inner(Margin::new(0, 1))
    } else {
        area
    };
    if inner.height == 0 {
        return;
    }

    if let Some(status) = &state.pending_login {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                status.clone(),
                Style::new().fg(Color::DarkGray),
            ))),
            inner,
        );
    } else if let Some(secret) = &state.pending_secret {
        render_secret_input(secret, inner, frame);
    } else if state.streaming {
        // The progress line lives in the conversation area; the band still
        // renders the (editable) prompt, because keys during a turn compose the
        // next message and Enter queues it — an invisible buffer would read as
        // the keys doing nothing, which is what this replaced.
        render_prompt_lines(input, inner, frame);
    } else {
        render_prompt_lines(input, inner, frame);
    }
}

/// Render the editable buffer, one row per line, and place the terminal cursor.
///
/// Only the first line carries the `> ` marker; continuations are indented to
/// line up under it, so a pasted block reads as one message rather than as
/// several prompts.
fn render_prompt_lines(input: &InputEditor, inner: Rect, frame: &mut Frame) {
    let content_width = (inner.width as usize).saturating_sub(2).max(1);
    let (lines, cursor_row, cursor_col) =
        wrap_prompt(input.buffer(), input.cursor(), content_width);
    let rows = inner.height as usize;
    // The window ends at the cursor's row, so typing at the end of a block
    // longer than the box keeps the caret on screen instead of below it.
    let first = cursor_row.saturating_sub(rows.saturating_sub(1));

    let marker_style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
    let visible: Vec<Line> = lines
        .iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .map(|(index, line)| {
            let marker = if index == 0 { "> " } else { "  " };
            Line::from(vec![
                Span::styled(marker, marker_style),
                Span::raw(line.clone()),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(Text::from(visible)), inner);

    // Past the marker and the characters before the cursor on its own line, so
    // inline edits land where a person expects.
    // Clamped to the box: a row filled to the last column puts the cursor one
    // cell past it, which drew the caret on the border.
    let right_edge = inner.x + inner.width.saturating_sub(1);
    let col = (inner.x + 2 + cursor_col as u16).min(right_edge);
    let row = inner.y + (cursor_row - first) as u16;
    frame.set_cursor_position(Position::new(col, row));
}

/// Render the masked API-key entry in place of the editable prompt: the
/// provider's label, one `*` per typed character, and the keys that finish
/// the entry. The key itself is never on screen, and the cursor sits just
/// after the mask so the box still reads as a live input.
fn render_secret_input(secret: &SecretInput, inner: Rect, frame: &mut Frame) {
    let prefix = format!("{} API key: ", secret.id.profile().label);
    let masked = secret.masked();
    let marker_style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
    let line = Line::from(vec![
        Span::styled(prefix.clone(), marker_style),
        Span::raw(masked.clone()),
        Span::styled(
            "  (Enter to save, Esc to cancel)",
            Style::new().fg(Color::DarkGray),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), inner);
    let col = inner.x + prefix.chars().count() as u16 + masked.chars().count() as u16;
    // A pasted key runs past the box's width; the stars clip at the edge, and
    // the cursor parks there rather than off-frame.
    let col = col.min(inner.x + inner.width.saturating_sub(1));
    frame.set_cursor_position(Position::new(col, inner.y));
}

/// Render the command-completion menu floating just above the input box, when the
/// buffer is a `/`-prefix. The menu overlays the bottom of the transcript (the
/// newest lines are transient while typing); no border, like Claude Code's menu.
fn render_completion_popup(input: &InputEditor, area: Rect, input_area: Rect, frame: &mut Frame) {
    let Some(completion) = input.completion() else {
        return;
    };
    // There must be at least one row above the input box for the menu.
    if input_area.y <= area.y {
        return;
    }
    let available = (input_area.y - area.y) as usize;
    let height = completion.matches.len().min(available) as u16;
    if height == 0 {
        return;
    }
    let popup_area = Rect {
        x: area.x,
        y: input_area.y - height,
        width: area.width,
        height,
    };
    let mut lines: Vec<Line> = Vec::with_capacity(completion.matches.len());
    for (index, row) in completion.matches.iter().enumerate() {
        let selected = index == completion.selected;
        let name_style = if selected {
            Style::new()
                .bg(Color::Blue)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD)
        };
        let desc_style = if selected {
            Style::new().bg(Color::Blue).fg(Color::Black)
        } else {
            Style::new().fg(Color::DarkGray)
        };
        // A command name replaces the whole buffer, so it is shown the way it
        // is typed, `/`-prefixed; a provider id fills an argument after
        // `/login `, which already has its own slash.
        let name = match completion.kind {
            CompletionKind::Command => format!("/{}", row.name),
            CompletionKind::LoginProvider => row.name.to_string(),
            CompletionKind::File => format!("@{}", row.name),
        };
        lines.push(Line::from(vec![
            Span::styled(name, name_style),
            Span::styled(format!("  {}", row.description), desc_style),
        ]));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), popup_area);
}

/// How many terminal rows `text` occupies once word-wrapped to `width`.
///
/// ratatui's own `Paragraph::line_count` is gated behind an unstable feature, so
/// this reimplements the greedy word wrap it uses. It only feeds the tail-scroll
/// offset, so being a row out is cosmetic -- but being *systematically* short is
/// not, which is what using the unwrapped `Text::height` was.
pub(crate) fn wrapped_height(text: &Text<'_>, width: u16) -> usize {
    if width == 0 {
        return text.height();
    }
    text.lines
        .iter()
        .map(|line| wrapped_line_rows(line, width as usize))
        .sum()
}

/// Rows one logical line takes at `width`. An empty line still takes one.
///
/// Measured by ratatui's own wrapping, the code that draws the line. A copy of
/// its rules here counted characters rather than cells, so a reply in Chinese
/// or with emoji wrapped to more rows than were counted and its end could not
/// be scrolled into view.
fn wrapped_line_rows(line: &Line<'_>, width: usize) -> usize {
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    Paragraph::new(line.clone())
        .wrap(Wrap { trim: false })
        .line_count(width)
        .max(1)
}

/// Widen every rule the markdown drew (a line ending in [`RULE`]) to `width`,
/// so a `---` or a code fence's frame spans the window instead of stopping at
/// a fixed length that looked stubby on a wide terminal and wrapped on a
/// narrow one.
fn fit_rules(lines: &mut [Line<'_>], width: u16) {
    for line in lines {
        let Some(last) = line.spans.last() else {
            continue;
        };
        if last.content != RULE {
            continue;
        }
        let before: usize = line.spans[..line.spans.len() - 1]
            .iter()
            .map(Span::width)
            .sum();
        let fill = usize::from(width).saturating_sub(before).max(1);
        if let Some(last) = line.spans.last_mut() {
            last.content = "─".repeat(fill).into();
        }
    }
}

/// Keep a scrolled-back view on the line being read: grow `scroll_up` by the
/// rows the transcript gained since the last frame. Only counted while scrolled
/// back, since a full wrap per frame is the cost the tail window avoids, and
/// reset on a width change, where the rows grew from rewrapping, not arrival.
fn anchor_scroll(state: &mut TuiState, text: &Text<'_>, width: u16) {
    if state.scroll_up == 0 {
        state.scroll_anchor = None;
        return;
    }
    let rows = wrapped_height(text, width);
    if let Some((anchored_width, anchored_rows)) = state.scroll_anchor
        && anchored_width == width
    {
        state.scroll_up += rows.saturating_sub(anchored_rows);
    }
    state.scroll_anchor = Some((width, rows));
}

/// The row that says the view has left the tail, and how to get back to it.
fn scrolled_back_line(rows_below: usize) -> Line<'static> {
    let noun = if rows_below == 1 { "row" } else { "rows" };
    Line::from(Span::styled(
        format!("↓ {rows_below} {noun} below · PageDown or the wheel to follow"),
        Style::new().fg(Color::Black).bg(Color::DarkGray),
    ))
}

/// The part of a transcript the live view shows: from line `start`, scrolled
/// down `scroll` rows, with `scroll_up` clamped to what the content allows.
struct TailWindow {
    scroll: u16,
    scroll_up: usize,
    start: usize,
}

/// Find the lines that fill a `height`-row view sitting `scroll_up` rows above
/// the bottom, walking up from the last line and stopping once they are
/// covered. Work is proportional to how far up the view is, not to the length
/// of the transcript.
fn tail_window(lines: &[Line<'_>], width: u16, height: usize, scroll_up: usize) -> TailWindow {
    let wanted = height + scroll_up;
    let mut rows = 0usize;
    let mut start = lines.len();
    while start > 0 && rows < wanted {
        start -= 1;
        rows += wrapped_line_rows(&lines[start], usize::from(width));
    }
    // Ran out of lines first: the view is at the top, so the offset cannot be
    // more than the content above the bottom screenful.
    let scroll_up = scroll_up.min(rows.saturating_sub(height));
    let scroll = rows.saturating_sub(height + scroll_up);
    TailWindow {
        scroll: u16::try_from(scroll).unwrap_or(u16::MAX),
        scroll_up,
        start,
    }
}

/// The line an `offset`-rows-from-the-top view starts in, and the rows into
/// that line it starts at.
fn head_window(lines: &[Line<'_>], width: u16, offset: usize) -> (usize, u16) {
    let mut rows_before = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let rows = wrapped_line_rows(line, usize::from(width));
        if rows_before + rows > offset {
            let into = offset - rows_before;
            return (index, u16::try_from(into).unwrap_or(u16::MAX));
        }
        rows_before += rows;
    }
    (lines.len(), 0)
}

/// The braille spinner Claude Code uses, advanced one frame per
/// [`SPINNER_INTERVAL`] of wall time. The frame is derived from the turn's
/// elapsed time rather than a counter the driver mutates, so it is
/// deterministic and never desyncs from the elapsed seconds shown beside it.
///
/// `pub(crate)`: the plain REPL's live status line (`crate::repl`) redraws the
/// same spinner in place at the terminal cursor, and reuses this and
/// [`SPINNER_INTERVAL`] rather than keeping a second glyph set in sync by hand.
pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub(crate) const SPINNER_INTERVAL: Duration = Duration::from_millis(100);

/// The spinner glyph for `elapsed` time into the animation.
pub(crate) fn spinner_frame(elapsed: Duration) -> &'static str {
    let ticks = elapsed.as_millis() / SPINNER_INTERVAL.as_millis();
    SPINNER_FRAMES[ticks as usize % SPINNER_FRAMES.len()]
}

/// The live progress line's text, without the spinner glyph: elapsed time
/// plus real-time token counts (↑ uploaded, ↓ generated), e.g.
/// `"working… 3s (↑1.2k, ↓340)"`.
///
/// Split from [`progress_line`] so the plain REPL's status line can share the
/// exact phrasing without depending on ratatui's `Line`/`Span` types.
pub(crate) fn progress_label(
    elapsed: Duration,
    uploaded_tokens: u64,
    downloaded_tokens: u64,
    is_thinking: bool,
) -> String {
    let prefix = if is_thinking {
        "thinking…"
    } else {
        "working…"
    };
    let mut label = format!("{prefix} {}s", elapsed.as_secs());

    let uploaded_str = if uploaded_tokens > 0 {
        Some(format!("↑{}", format_token_count(uploaded_tokens)))
    } else {
        None
    };

    let downloaded_str = if downloaded_tokens > 0 {
        Some(format!("↓{}", format_token_count(downloaded_tokens)))
    } else {
        None
    };

    match (uploaded_str, downloaded_str) {
        (Some(up), Some(down)) => {
            label.push_str(&format!(" ({up}, {down})"));
        }
        (Some(up), None) => {
            label.push_str(&format!(" ({up})"));
        }
        (None, Some(down)) => {
            label.push_str(&format!(" ({down})"));
        }
        (None, None) => {}
    }
    label
}

/// The live progress line shown at the tail of the conversation while a turn
/// streams: an animated spinner plus the turn's elapsed time and real-time
/// token count (uploaded and generated tokens).
fn progress_line(
    started: Option<Instant>,
    uploaded_tokens: u64,
    downloaded_tokens: u64,
    is_thinking: bool,
) -> Line<'static> {
    let elapsed = started.map(|t| t.elapsed()).unwrap_or_default();
    let glyph = Span::styled(
        format!("{} ", spinner_frame(elapsed)),
        Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
    );
    let label = progress_label(elapsed, uploaded_tokens, downloaded_tokens, is_thinking);
    Line::from(vec![
        glyph,
        Span::styled(label, Style::new().fg(Color::DarkGray)),
    ])
}

pub(crate) fn format_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Stitch every transcript [`Item`]] into the body the view draws. A blank line
/// separates items so a new turn, tool, or error reads as its own block. Shares
/// `item_text` with the render, so an item looks the same the moment it
/// streams and after it closes.
///
/// `streaming` says the last item may still be growing, so a reply there is
/// rendered without the markdown cache; see [`render_markdown_cached`].
pub fn transcript_text(transcript: &[Item], streaming: bool) -> Text<'static> {
    transcript_text_with(transcript, false, streaming)
}

/// The pager's rendering: every thinking block and tool body expanded, no
/// matter how the transcript's own `/thinking` and `/tools` toggles are set.
/// The pager is the surface for *reading the detail*; opening it to inspect a
/// tool call and finding the same collapsed `ⓘ`/`✓` headers as the screen
/// behind would make it a second copy of that screen rather than a way in.
/// A rendering choice, not a state change: closing the pager leaves the
/// transcript's collapse preferences exactly as they were.
pub fn transcript_text_expanded(transcript: &[Item], streaming: bool) -> Text<'static> {
    transcript_text_with(transcript, true, streaming)
}

fn transcript_text_with(transcript: &[Item], expand: bool, streaming: bool) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, item) in transcript.iter().enumerate() {
        if index > 0 {
            lines.push(Line::raw(""));
        }
        let growing = streaming && index + 1 == transcript.len();
        match item {
            Item::Assistant(text) if growing => lines.extend(render_markdown_live(text)),
            _ => lines.extend(item_text_with(item, expand)),
        }
    }
    Text::from(lines)
}

/// Soft-wrap the prompt buffer to `width` columns and compute the visual cursor
/// row and column.
///
/// Returns `(visual_lines, cursor_visual_row, cursor_visual_col)`.
///
/// **Columns are display cells, not characters.** A CJK character or an emoji
/// takes two, a combining mark none, and counting characters wrapped a wide
/// line late (ratatui then cut it at the box edge) and put the cursor
/// half-way back along the text it was meant to follow.
pub(crate) fn wrap_prompt(
    buffer: &str,
    cursor: usize,
    width: usize,
) -> (Vec<String>, usize, usize) {
    let width = width.max(1);
    // Each row is an exact slice of the buffer, kept with its byte start, so
    // the cursor maps onto a row by offset alone.
    let mut rows: Vec<(String, usize)> = Vec::new();
    let mut offset = 0;
    for logical in buffer.split('\n') {
        wrap_prompt_line(logical, offset, width, &mut rows);
        offset += logical.len() + 1;
    }

    let mut cursor = cursor.min(buffer.len());
    while !buffer.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let row = rows
        .iter()
        .rposition(|(_, start)| *start <= cursor)
        .unwrap_or(0);
    let (text, start) = &rows[row];
    let mut into = (cursor - start).min(text.len());
    while !text.is_char_boundary(into) {
        into -= 1;
    }
    let column = UnicodeWidthStr::width(&text[..into]);
    (
        rows.into_iter().map(|(text, _)| text).collect(),
        row,
        column,
    )
}

/// Greedy word wrap of one logical line into `rows`, breaking a word wider
/// than the box at the last character that fits.
fn wrap_prompt_line(line: &str, base: usize, width: usize, rows: &mut Vec<(String, usize)>) {
    let mut current = String::new();
    let mut current_start = base;
    let mut used = 0usize;
    let mut position = base;
    for (index, word) in line.split(' ').enumerate() {
        let word_width = UnicodeWidthStr::width(word);
        let word_start = position;
        position += word.len() + 1;
        if index > 0 {
            if used + 1 + word_width <= width {
                current.push(' ');
                current.push_str(word);
                used += 1 + word_width;
                continue;
            }
            rows.push((std::mem::take(&mut current), current_start));
        }
        let mut rest = word;
        let mut rest_start = word_start;
        while UnicodeWidthStr::width(rest) > width {
            let cut = fitting_prefix(rest, width);
            rows.push((rest[..cut].to_string(), rest_start));
            rest_start += cut;
            rest = &rest[cut..];
        }
        current.push_str(rest);
        current_start = rest_start;
        used = UnicodeWidthStr::width(rest);
    }
    rows.push((current, current_start));
}

/// Bytes of the longest prefix of `text` that fits in `width` cells, never
/// less than one character, so a character wider than the box still advances.
fn fitting_prefix(text: &str, width: usize) -> usize {
    let mut used = 0usize;
    for (index, ch) in text.char_indices() {
        let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cells > width && index > 0 {
            return index;
        }
        used += cells;
    }
    text.len()
}

/// Render one [`Item`] to a [`Text`] block. Used by [`transcript_text`] and the
/// snapshot tests, so an item looks the same the moment it streams and after it
/// closes.
pub fn item_text_with(item: &Item, expand: bool) -> Text<'static> {
    match item {
        Item::User(text) => Text::from(user_lines(text)),
        Item::Assistant(text) => render_markdown_cached(text),
        Item::Thinking { text, collapsed } => {
            if *collapsed && !expand {
                Text::from(thinking_marker())
            } else {
                Text::from(
                    text.lines()
                        .map(|line| {
                            Line::from(Span::styled(
                                line.to_string(),
                                Style::new().fg(Color::DarkGray),
                            ))
                        })
                        .collect::<Vec<Line>>(),
                )
            }
        }
        Item::Tool(view) => tool_text_with(view, expand),
        // One row per line of the message: a span drops its newlines, which
        // ran a multi-line provider error together into one unreadable row.
        Item::Error(message) => Text::from(
            format!("error: {message}")
                .lines()
                .map(|line| Line::from(Span::styled(line.to_string(), Style::new().fg(Color::Red))))
                .collect::<Vec<_>>(),
        ),
    }
}

/// A user turn in the transcript: the `> ` marker on the first row, every
/// continuation row indented to line up under it, one buffer row per line.
/// The bug this replaces: the whole text went into one [`Line`], and ratatui
/// does not split a span on `\n`, so a pasted multi-line prompt rendered as
/// one mashed row with the newlines swallowed instead of as the block the
/// input box showed while it was being composed.
fn user_lines(text: &str) -> Vec<Line<'static>> {
    let marker_style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            let marker = if index == 0 { "> " } else { "  " };
            Line::from(vec![
                Span::styled(marker, marker_style),
                Span::raw(line.to_string()),
            ])
        })
        .collect()
}

fn thinking_marker() -> Line<'static> {
    Line::from(Span::styled("ⓘ thinking", Style::new().fg(Color::DarkGray)))
}

fn tool_text_with(view: &ToolView, expand: bool) -> Text<'static> {
    let (marker, color) = tool_glyph(view.status);
    let collapsed_with_body = view.body.is_some() && view.collapsed && !expand;
    let mut header = vec![
        Span::styled(
            format!("{marker} {}", view.name),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(view.args_summary.clone(), Style::new().fg(Color::Gray)),
        Span::raw(" "),
        Span::styled(status_label(view.status), Style::new().fg(color)),
    ];
    // A collapsed body that never says so is only discoverable by knowing
    // Ctrl+O exists ahead of time. This is the one hint that it does.
    if collapsed_with_body {
        header.push(Span::styled(
            " (Ctrl+O for details)",
            Style::new().fg(Color::DarkGray),
        ));
    }
    let mut lines = vec![Line::from(header)];
    // The body is collapsible and collapsed by default past a size threshold;
    // expanding it is a later pass. Rendered when present and expanded. Lines
    // that look like a diff (`+`/`-`) tint green/red, with the specific
    // changed words (`edit`'s own [-.-]/{+.+} markers) bolded on top, so a
    // change reads at a glance without opening a dedicated diff view.
    //
    // Diff colouring only for a diff: applied to every body, `ls -l` printed
    // each file red (`-rw-r--r--` reads as a removed line) and a markdown file
    // read back turned its bullets red. Tabs become spaces because ratatui
    // drops control characters, which flattened Go and Makefile indentation.
    if let Some(body) = &view.body
        && (!view.collapsed || expand)
    {
        let diff = view.name == EDIT_TOOL || is_unified_diff(body);
        // Capped on screen, whole in the pager: a test run or a long diff
        // used to push the conversation off the top of the screen, which is
        // the reading Claude Code's `+N lines` fold exists to prevent.
        let limit = if expand {
            usize::MAX
        } else {
            MAX_INLINE_BODY_LINES
        };
        let (body_lines, hidden) = body_lines(body, diff, limit);
        lines.extend(body_lines);
        if hidden > 0 {
            lines.push(more_lines(format!("… +{hidden} lines (Ctrl+O for all)")));
        }
    }
    Text::from(lines)
}

/// A tool body or a diff, one row per line up to `limit`, and how many lines
/// were left out.
///
/// A diff's lines are coloured by sign with the changed words picked out, and
/// its hunk headers are cyan rather than the context lines' grey: they are
/// where the change is, which is the first thing a reader wants. Anything else
/// is grey. Tabs become spaces because ratatui drops control characters, which
/// flattened Go and Makefile indentation.
fn body_lines(body: &str, diff: bool, limit: usize) -> (Vec<Line<'static>>, usize) {
    let lines = body
        .lines()
        .take(limit)
        .map(|line| {
            let line = line.replace('\t', TAB_AS_SPACES);
            // A gutter rather than an indent: it ties the body to the header
            // above it at column 0, the way a block quote is marked.
            let mut spans = vec![Span::styled("│ ", Style::new().fg(Color::DarkGray))];
            if !diff {
                spans.push(Span::styled(line, Style::new().fg(Color::DarkGray)));
            } else if line.starts_with("@@ ") {
                spans.push(Span::styled(line, Style::new().fg(Color::Cyan)));
            } else {
                spans.extend(highlight_diff_line(&line));
            }
            Line::from(spans)
        })
        .collect();
    let hidden = body.lines().count().saturating_sub(limit);
    (lines, hidden)
}

/// The dim italic row that says how much of a body was folded away.
fn more_lines(text: String) -> Line<'static> {
    Line::from(Span::styled(
        text,
        Style::new()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::ITALIC),
    ))
}

/// A dim line once the conversation passes [`CONTEXT_WARNING_PERCENT`] of the
/// size at which the engine compacts it, so the compaction that summarizes
/// older turns away does not arrive unannounced. Measured against the
/// engine's budget, not the model's window: compaction comes well before the
/// window fills, since the reply needs room too.
fn context_warning(state: &TuiState) -> Option<Line<'static>> {
    let budget = state.context_budget.filter(|&budget| budget > 0)?;
    let percent = (state.status.context_tokens * PERCENT / budget).min(PERCENT);
    (percent >= CONTEXT_WARNING_PERCENT).then(|| {
        Line::from(Span::styled(
            format!(
                "context {percent}% of the way to compaction: older turns will be summarized soon (/compact now to choose when)"
            ),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::DIM),
        ))
    })
}

/// The first screen of a session, before anything has been said: what this
/// is, where it is pointed, and the handful of keys worth knowing, the way
/// Claude Code and Pi open, so nothing has to be discovered by already knowing
/// to press `?`. `area` is the transcript region the screen fills, which is what places the
/// tips at its foot.
fn welcome_text(state: &TuiState, area: Rect) -> Text<'static> {
    let accent = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("✻ ", accent),
            Span::styled("summer-code", accent),
            Span::styled(format!(" {}", env!("CARGO_PKG_VERSION")), dim),
        ]),
        Line::from(Span::styled(state.status.cwd.clone(), dim)),
        Line::from(vec![
            Span::styled("model ", dim),
            Span::raw(state.status.model.clone()),
            Span::styled(" · mode ", dim),
            Span::raw(state.execution_mode.as_str()),
        ]),
    ];
    let mut tips = Vec::new();
    for row in WELCOME_TIPS {
        let mut spans = Vec::new();
        for (key, what) in *row {
            spans.push(Span::styled(
                *key,
                Style::new().add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(format!(" {what}   "), dim));
        }
        tips.push(Line::from(spans));
    }
    // The tips sit on the rows just above the prompt, where the keys they
    // name are used; the blank rows between them and the banner absorb the
    // rest of the area. One blank row at least, so a short window still
    // separates the two.
    let used = wrapped_height(&Text::from(lines.clone()), area.width)
        + wrapped_height(&Text::from(tips.clone()), area.width);
    let gap = usize::from(area.height).saturating_sub(used).max(1);
    lines.extend(std::iter::repeat_n(Line::raw(""), gap));
    lines.extend(tips);
    Text::from(lines)
}

/// A plan as a checklist: a header counting the finished steps, then one row
/// per step, done steps checked and dimmed, the active one marked and bold.
///
/// A completed plan checks every step whatever its `active_step` says, and a
/// blocked one marks its active step as where it stalled.
fn plan_lines(plan: &PlanDisplay) -> Vec<Line<'static>> {
    let done = match plan.progress {
        PlanProgress::Completed => plan.steps.len(),
        PlanProgress::Blocked | PlanProgress::InProgress => {
            plan.active.map_or(0, |active| active.saturating_sub(1))
        }
    };
    let mut lines = vec![Line::from(Span::styled(
        format!("plan {done}/{}", plan.steps.len()),
        Style::new()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    ))];
    for (index, step) in plan.steps.iter().enumerate() {
        let (marker, style) = if index < done {
            (
                "☒",
                Style::new()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::CROSSED_OUT),
            )
        } else if index == done && plan.progress == PlanProgress::Blocked {
            (
                "✗",
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            )
        } else if index == done && plan.active.is_some() {
            (
                "▶",
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )
        } else {
            ("☐", Style::new())
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{marker} "), style),
            Span::styled(step.clone(), style),
        ]));
    }
    lines
}

/// A permission prompt's diff, capped at [`MAX_PROMPT_DIFF_LINES`] with a
/// count of what was cut. No pager hint: the prompt owns the keys while it is
/// open, so Ctrl+O would not reach the pager.
fn prompt_diff_lines(diff: &str) -> Vec<Line<'static>> {
    let (mut lines, hidden) = body_lines(diff, true, MAX_PROMPT_DIFF_LINES);
    if hidden > 0 {
        lines.push(more_lines(format!("… {hidden} more lines")));
    }
    lines
}

/// Whether `body` is a unified diff: a hunk header or a file header line.
fn is_unified_diff(body: &str) -> bool {
    body.lines().any(|line| {
        line.starts_with("@@ ") || line.starts_with("diff --git ") || line.starts_with("+++ ")
    })
}

/// `TimedOut` shares red with `Denied`/`Failed`, not `Running`'s yellow: a
/// timeout is a failure the tool did not recover from, and coloring it like
/// an in-flight call read as "still going" at a glance. The glyph still
/// differs (`⏱` vs `✗`), so *which* failure it was stays legible up close.
fn tool_glyph(status: ToolStatus) -> (&'static str, Color) {
    match status {
        ToolStatus::Running => ("●", Color::Yellow),
        ToolStatus::Done => ("✓", Color::Green),
        ToolStatus::Denied | ToolStatus::Failed => ("✗", Color::Red),
        ToolStatus::TimedOut => ("⏱", Color::Red),
        ToolStatus::Pending => ("○", Color::DarkGray),
    }
}

fn status_label(status: ToolStatus) -> &'static str {
    match status {
        ToolStatus::Running => "running",
        ToolStatus::Done => "done",
        ToolStatus::Denied => "denied",
        ToolStatus::Failed => "failed",
        ToolStatus::TimedOut => "timed out",
        ToolStatus::Pending => "pending",
    }
}

/// Render an open `/model` picker: a title naming the stage, then one row per
/// choice with the selection highlighted the same way
/// [`render_completion_popup`] highlights its menu. The driver owns every key
/// while this is open; this only draws.
///
/// One row in `/model`'s Copilot list: the model's friendly name (or id when
/// the API sent none), with its context window in thousands when the API
/// reported one -- the same two facts a Copilot-aware editor surfaces beside
/// each model. The id is what the chat endpoint receives; the label is just
/// what the picker shows.
fn copilot_model_label(model: &provider::CopilotModel) -> String {
    let name = model.display_name().to_string();
    match model.max_context_window_tokens {
        Some(tokens) => format!("{name} ({})", format_context_tokens(tokens)),
        None => name,
    }
}

/// Compact context-window suffix: `128000` -> `128K`, `2000000` -> `2.0M`.
/// Shared by the model picker and the statusline's `{ctx}` variable, so the
/// window reads the same in both.
pub(crate) fn format_context_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else {
        format!("{}K", tokens / 1_000)
    }
}

/// The first row index a picker renders so `selected` stays inside the visible
/// `window` of rows without the window running past `total`. Pure so the
/// scroll-keeps-the-selection-visible behavior is unit-testable without a
/// frame; the failure mode it pins is a long Copilot catalog whose highlight
/// scrolls off-screen the moment Down moves past the first page.
fn picker_window_start(selected: usize, total: usize, window: usize) -> usize {
    if total <= window {
        0
    } else {
        (selected + 1).saturating_sub(window).min(total - window)
    }
}

/// Summary lines for the currently active session, rendered at the top of the
/// `/resume` session picker so the user sees their current session context
/// (session id, turns, token spend, first user message) before picking a past session.
fn active_session_summary_lines(state: &TuiState) -> (Line<'static>, Line<'static>) {
    let turns = state.usage.len().max(
        state
            .transcript
            .iter()
            .filter(|i| matches!(i, Item::User(_)))
            .count(),
    );
    let turns_label = if turns == 1 {
        "1 turn".to_string()
    } else {
        format!("{turns} turns")
    };
    let preview = state
        .transcript
        .iter()
        .find_map(|item| match item {
            Item::User(text) => {
                let line = text.lines().next().unwrap_or("").trim();
                if line.is_empty() {
                    None
                } else {
                    Some(truncate(line, ACTIVE_SESSION_PREVIEW_LIMIT))
                }
            }
            _ => None,
        })
        .unwrap_or_else(|| "new session".to_string());
    let preview = match &state.session_title {
        Some(title) => truncate(title, ACTIVE_SESSION_PREVIEW_LIMIT),
        None => preview,
    };

    let age = state
        .turn_starts
        .first()
        .map(|&t| format_age(t))
        .unwrap_or_else(|| "just now".to_string());

    let summary = Line::from(vec![
        Span::styled(
            "  Active: ",
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::raw(preview),
        Span::styled(" • ", Style::new().fg(Color::DarkGray)),
        Span::styled(age, Style::new().fg(Color::DarkGray)),
        Span::styled(" • ", Style::new().fg(Color::DarkGray)),
        Span::raw(turns_label),
        Span::styled(" • ", Style::new().fg(Color::DarkGray)),
        Span::raw(format!("{} tokens", state.status.total_tokens)),
    ]);

    let header = Line::from(Span::styled(
        "  Past sessions (select to resume):",
        Style::new().fg(Color::DarkGray),
    ));

    (summary, header)
}

/// The `/model` picker as a floating list above the input box -- the same place
/// [`render_completion_popup`] floats the command menu -- so the prompt at the
/// bottom stays the prompt (and the filter), and the choices read as a palette
/// stacked above it rather than replacing the prompt. No border, matching the
/// completion menu's look.
fn render_picker_popup(
    state: &TuiState,
    input: &InputEditor,
    area: Rect,
    input_area: Rect,
    frame: &mut Frame,
) {
    let Some(picker) = &state.pending_picker else {
        return;
    };
    // Need at least one row of clearance above the input box.
    if input_area.y <= area.y {
        return;
    }
    if let PickerStage::Effort { model, levels, .. } = &picker.stage {
        render_effort_slider(model, levels, picker.selected, area, input_area, frame);
        return;
    }
    let available = (input_area.y - area.y) as usize;
    let matching = picker.matching(input.buffer());
    let rows: Vec<String> = match &picker.stage {
        PickerStage::Models {
            profile,
            dynamic_models,
        } => match dynamic_models {
            Some(models) => matching
                .iter()
                .map(|&i| copilot_model_label(&models[i]))
                .collect(),
            None => matching
                .iter()
                .map(|&i| profile.models[i].name.to_string())
                .collect(),
        },
        PickerStage::Providers { profiles } => matching
            .iter()
            .map(|&i| profiles[i].label.to_string())
            .collect(),
        PickerStage::Sessions { rows } => matching
            .iter()
            .map(|&i| format!("{:>10}  {}", rows[i].age, rows[i].preview))
            .collect(),
        PickerStage::Rewind { rows } => matching
            .iter()
            .map(|&i| rows[i].lines().next().unwrap_or_default().to_string())
            .collect(),
        PickerStage::Effort { .. } => unreachable!("handled above"),
    };
    let total = rows.len();

    let (header_lines, header_height) = match &picker.stage {
        PickerStage::Sessions { .. } => {
            let (summary, header) = active_session_summary_lines(state);
            if available >= 3 {
                (vec![summary, header], 2usize)
            } else if available == 2 {
                (vec![summary], 1usize)
            } else {
                (Vec::new(), 0usize)
            }
        }
        _ => (Vec::new(), 0usize),
    };

    let list_available = available.saturating_sub(header_height);
    let list_height = total.min(list_available);
    let height = (header_height + list_height) as u16;
    if height == 0 {
        return;
    }
    let popup_area = Rect {
        x: area.x,
        y: input_area.y - height,
        width: area.width,
        height,
    };

    let mut lines: Vec<Line> = Vec::with_capacity(header_height + list_height);
    lines.extend(header_lines);

    if list_height > 0 {
        // Scroll the window to keep the selection visible within the popup.
        let window = list_height;
        let start = picker_window_start(picker.selected, total, window);
        let end = (start + window).min(total);
        for (offset, row) in rows[start..end].iter().enumerate() {
            let style = if start + offset == picker.selected {
                Style::new()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            lines.push(Line::from(Span::styled(format!("  {row}"), style)));
        }
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), popup_area);
}

/// Render a minimal reasoning effort selection slider widget above the input box.
fn render_effort_slider(
    model: &str,
    levels: &[String],
    selected: usize,
    area: Rect,
    input_area: Rect,
    frame: &mut Frame,
) {
    if levels.is_empty() {
        return;
    }
    let height = 2u16;
    if input_area.y < area.y + height {
        return;
    }
    let popup_area = Rect {
        x: area.x,
        y: input_area.y - height,
        width: area.width,
        height,
    };

    let active_level = levels.get(selected).map(|s| s.as_str()).unwrap_or("");

    let mut slider_spans = Vec::new();
    slider_spans.push(Span::raw("  "));

    for (i, level) in levels.iter().enumerate() {
        if i > 0 {
            let connector = if i <= selected {
                Span::styled("──", Style::new().fg(Color::Cyan))
            } else {
                Span::styled("──", Style::new().fg(Color::DarkGray))
            };
            slider_spans.push(connector);
        }

        let is_sel = i == selected;
        if is_sel {
            slider_spans.push(Span::styled(
                format!(" [ {level} ] "),
                Style::new()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            slider_spans.push(Span::styled(
                format!(" {level} "),
                Style::new().fg(Color::DarkGray),
            ));
        }
    }

    let lines = vec![
        Line::from(vec![
            Span::styled(
                "  Effort: ",
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("[ {active_level} ]"),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  ({model})"), Style::new().fg(Color::DarkGray)),
        ]),
        Line::from(slider_spans),
    ];

    frame.render_widget(Paragraph::new(Text::from(lines)), popup_area);
}

/// Render the auto-mode acceptance line: the newest command the mode answered
/// for, one row directly above the input box. Transient by design -- the
/// banner-shaped display it replaced stacked every acceptance of a turn into a
/// wall of `Auto-accepted:` lines held over the transcript for the whole turn;
/// one line, replaced by each newer acceptance and dropped
/// `AUTO_ACCEPT_TIMEOUT` later, keeps the fact visible without the wall.
/// Cyan, not the banner's yellow: the two sit one row apart above the prompt,
/// and a held error already claims yellow's alarm weight -- this line is
/// neither an error nor a result, just a running commentary on auto mode.
/// Reports whether a row was drawn, so
/// [`render_pending_message`] can float the banner above it.
fn render_auto_accepted(state: &TuiState, area: Rect, input_area: Rect, frame: &mut Frame) -> bool {
    let Some(description) = state.auto_accepted_line() else {
        return false;
    };
    // There must be one row above the input box for the line.
    if input_area.y <= area.y {
        return false;
    }
    let row = Rect {
        y: input_area.y - 1,
        height: 1,
        ..input_area
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("auto: ", Style::new().fg(Color::DarkGray)),
            Span::styled(description.to_string(), Style::new().fg(Color::Cyan)),
        ])),
        row,
    );
    true
}

/// Render the latest system message floating just above the input box, the
/// same technique [`render_completion_popup`] uses: it overlays the bottom of
/// the transcript rather than the input box itself, so the editable prompt
/// underneath is never displaced or hidden. Every command result, login-flow
/// update, and inline error passes through
/// [`crate::tui::state::TuiState::notify`] to get here, so nothing lands only
/// in the transcript where a busy screen could bury it before it is read. All
/// of them stay -- a message never overwrites the one before it, since two
/// shown back to back (the device flow's code, immediately followed by its
/// browser prompt) must both stay readable -- until `/clear` empties the
/// list, or Esc dismisses a banner an error is holding. A `Notice`'s own
/// `sticky` flag colors it apart from a plain one (see
/// [`crate::tui::state::TuiState::notify_error`]); only the most recent lines
/// that fit are drawn, with a count of how many are not past that. `reserved`
/// rows directly above the input box are already taken (the acceptance
/// line's, when one is showing); the banner floats above those rather than
/// over them.
fn render_pending_message(
    state: &TuiState,
    area: Rect,
    input_area: Rect,
    reserved: u16,
    frame: &mut Frame,
) {
    if state.pending_messages.is_empty() {
        return;
    }
    let baseline = input_area.y.saturating_sub(reserved);
    // There must be at least one row above it for the banner.
    if baseline <= area.y {
        return;
    }
    let available = baseline - area.y;
    let held = state.banner_sticky();
    let mut all_lines: Vec<(bool, &str)> = state
        .pending_messages
        .iter()
        .flat_map(|notice| {
            let sticky = notice.sticky;
            notice.text.lines().map(move |line| (sticky, line))
        })
        .collect();
    // A held banner says how it leaves, since no timeout will do it for the
    // user: without the hint, "it never goes away" reads as a bug rather
    // than a choice. It also says how long it has been waiting, so a notice
    // that has sat unread for ten minutes does not look identical to one
    // that just arrived.
    let held_hint = state
        .pending_messages
        .iter()
        .filter(|notice| notice.sticky)
        .map(|notice| notice.at.elapsed())
        .max()
        .map(crate::tui::state::format_duration_compact)
        .filter(|age| !age.is_empty())
        .map_or_else(
            || "(Esc to dismiss)".to_string(),
            |age| format!("(Esc to dismiss · held {age})"),
        );
    if held {
        all_lines.push((false, held_hint.as_str()));
    }
    let capacity = available.min(MAX_MESSAGE_ROWS);
    if capacity == 0 {
        return;
    }
    // A row given to "N more" is a row taken from content, so only spend it
    // when there is truly something hidden and a second row to show past it.
    let show_hidden_count = all_lines.len() as u16 > capacity && capacity > 1;
    let content_rows = capacity - u16::from(show_hidden_count);
    let visible_from = all_lines.len().saturating_sub(content_rows as usize);
    let height = content_rows + u16::from(show_hidden_count);
    let message_area = Rect {
        x: area.x,
        y: baseline - height,
        width: area.width,
        height,
    };
    let error_style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let info_style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
    let chrome_style = Style::new().fg(Color::DarkGray);
    let mut lines: Vec<Line> = Vec::new();
    if show_hidden_count {
        lines.push(Line::from(Span::styled(
            format!("▲ {visible_from} more"),
            chrome_style,
        )));
    }
    // `saturating_sub`, not `- 1`: a notice whose text is empty contributes no
    // line to `all_lines`, and no `held` hint is pushed unless a notice
    // already made it non-empty, but nothing else here guarantees that.
    let last_index = all_lines.len().saturating_sub(1);
    lines.extend(
        all_lines[visible_from..]
            .iter()
            .enumerate()
            .map(|(index, (sticky, line))| {
                // The hint is chrome, not message content, so it renders dim
                // rather than in either notice color.
                let is_hint = held && visible_from + index == last_index;
                let style = if is_hint {
                    chrome_style
                } else if *sticky {
                    error_style
                } else {
                    info_style
                };
                Line::from(Span::styled((*line).to_string(), style))
            }),
    );
    frame.render_widget(Text::from(lines), message_area);
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests;
