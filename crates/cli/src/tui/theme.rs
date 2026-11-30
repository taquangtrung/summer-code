//! The TUI's palette: one accent and its blues, two greys, the three state
//! colours, and three background surfaces.
//!
//! **Colour is for meaning, not decoration.** Before this module every view
//! picked its own: the prompt marker was blue, the model name magenta, the
//! mode cyan, the context gauge green, tool names green or yellow or red by
//! status, so a quiet screen carried six hues and none of them stood out.
//! Here the blues mark structure (the prompt, headings, list markers, code,
//! the notice gutter), the greys carry everything secondary, magenta marks
//! the model's thinking, and green, yellow and red appear only where they
//! report a state: a finished, running or failed call, an added or removed
//! line, a warning. Backgrounds set blocks apart: a band behind each of your
//! prompts and each code block, a chip behind inline code, and the selection.
//!
//! Named ANSI colours where the terminal's theme should decide. The dimmed
//! grey and the backgrounds are greys from the 256-colour ramp instead: the
//! named dark grey is drawn so dark in many themes that dimmed text was hard
//! to read, and each background must differ from every text colour drawn on
//! it, which a blue name on a blue highlight did not.

use ratatui::style::{Color, Modifier, Style};

// ========================================================================
// Constants
// ========================================================================

/// What the accent is drawn in.
const ACCENT: Color = Color::Blue;

/// Secondary text: arguments, labels, values the eye reads second.
const SECONDARY: Color = Color::Gray;

/// Tertiary text: separators, gutters, hints, rules. A mid grey rather than
/// the named dark grey, which many themes draw too dark to read.
pub(crate) const MUTED: Color = Color::Indexed(246);

/// Behind a selected row: the lightest of the surfaces, so it shows over a
/// prompt or a code block, and still well under [`MUTED`] text.
const SELECTION: Color = Color::Indexed(238);

/// Behind each of your prompts, and inline code.
const SURFACE: Color = Color::Indexed(236);

/// Behind a code block: a shade under [`SURFACE`], so inline code inside a
/// list next to it still reads as a chip.
const CODE_BLOCK: Color = Color::Indexed(235);

// ========================================================================
// Functions
// ========================================================================

/// The prompt marker, headings, and anything that is the user's own.
pub(crate) fn accent() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

/// Secondary text.
pub(crate) fn secondary() -> Style {
    Style::new().fg(SECONDARY)
}

/// Separators, gutters, rules and hints.
pub(crate) fn muted() -> Style {
    Style::new().fg(MUTED)
}

/// A highlighted row in a menu, a picker or the transcript, and a mode badge:
/// a background and nothing else, so the text keeps its own colour and weight.
pub(crate) fn selected() -> Style {
    Style::new().bg(SELECTION)
}

/// Something finished as it should.
pub(crate) fn ok() -> Style {
    Style::new().fg(Color::Green)
}

/// Something in progress, or worth a second look.
pub(crate) fn warn() -> Style {
    Style::new().fg(Color::Yellow)
}

/// Something failed or was refused.
pub(crate) fn error() -> Style {
    Style::new().fg(Color::Red)
}

/// Inline code in assistant text: a chip, so it reads apart from prose even
/// where the terminal draws light blue close to the text colour.
pub(crate) fn code() -> Style {
    Style::new().fg(Color::LightBlue).bg(SURFACE)
}

/// The band behind a code block's lines.
pub(crate) fn code_block() -> Style {
    Style::new().bg(CODE_BLOCK)
}

/// The band behind each of your prompts.
pub(crate) fn prompt() -> Style {
    Style::new().bg(SURFACE)
}

/// A markdown heading: the accent for the top level, then lighter blues, so
/// the level shows at a glance without the `#` marks.
pub(crate) fn heading(level: usize) -> Style {
    let colour = match level {
        1 => ACCENT,
        2 => Color::LightBlue,
        _ => Color::Cyan,
    };
    Style::new().fg(colour).add_modifier(Modifier::BOLD)
}

/// A structural mark: a list bullet or number, the notice gutter, a code
/// block's language.
pub(crate) fn marker() -> Style {
    Style::new().fg(ACCENT)
}

/// The model's thinking: its glyph, so a folded block reads apart from a tool
/// call's row beside it.
pub(crate) fn thinking() -> Style {
    Style::new().fg(Color::Magenta)
}
