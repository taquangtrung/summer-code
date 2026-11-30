//! The TUI's palette: one accent, two greys, and the three state colours.
//!
//! **Colour is for meaning, not decoration.** Before this module every view
//! picked its own: the prompt marker was blue, the model name magenta, the
//! mode cyan, the context gauge green, tool names green or yellow or red by
//! status, so a quiet screen carried six hues and none of them stood out.
//! Here the accent marks what is yours or selected (the prompt, a heading, the
//! highlighted row), the greys carry everything secondary, and green, yellow
//! and red appear only where they report a state: a finished, running or
//! failed call, an added or removed line, a warning.
//!
//! Named ANSI colours rather than RGB, so the palette follows the user's
//! terminal theme in light and dark alike. The one exception is the selection
//! background, which must differ from every text colour so a selected row
//! keeps its own: the accent is blue, the greys are taken, and a blue name on
//! a blue highlight cannot be read.

use ratatui::style::{Color, Modifier, Style};

// ========================================================================
// Constants
// ========================================================================

/// What the accent is drawn in.
const ACCENT: Color = Color::Blue;

/// Secondary text: arguments, labels, values the eye reads second.
const SECONDARY: Color = Color::Gray;

/// Tertiary text: separators, gutters, hints, rules.
const MUTED: Color = Color::DarkGray;

/// Behind a selected row: a dark grey from the 256-colour ramp, darker than
/// [`MUTED`] text so that stays legible on it.
const SELECTION: Color = Color::Indexed(237);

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

/// Inline code in assistant text.
pub(crate) fn code() -> Style {
    Style::new().fg(Color::LightBlue)
}
