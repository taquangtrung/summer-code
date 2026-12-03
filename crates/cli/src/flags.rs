//! The command-line vocabulary: every flag, what it asks for, and the refusal
//! to start a session on arguments the binary does not recognize.
//!
//! **One walk reads every flag, and an unknown flag is an error, not a
//! silence.** The walk that rejects a name the binary does not know is the same
//! one that fills [`Args`], so a flag cannot be accepted here and read
//! differently elsewhere: a mistyped `--mdoe plan` refuses to start rather than
//! starting a session that can edit files and never mentions it. Values refuse to be
//! misread too (`--provider` and `--mode` reject an unrecognized value, because
//! a typo on a command line is an immediate, correctable mistake in a way a
//! stale stored preference is not).
//!
//! `--help` and `--version` are answered here, before anything else in `main`
//! runs: usage output must cost nothing -- no journal opened, no broker
//! entered, no config read -- which is the same ordering rule the headless
//! parse already follows.
//!
//! Hand-rolled rather than an argument-parsing crate. The vocabulary is a
//! dozen flags with no subcommands and no positional grammar beyond the one
//! prompt token that may follow [`PRINT_FLAG`], so the two registry arrays
//! below are the whole parser; a crate would buy generated help text at the
//! cost of a dependency nothing else in the binary needs.

use crate::print::{FORMAT_FLAG, GOAL_FLAG, PRINT_FLAG, PRINT_FLAG_SHORT};

// ========================================================================
// Constants
// ========================================================================

/// Force the plain line loop even on a TTY. The TUI is the default on a real
/// terminal; this and a piped stdout both fall back to [`crate::repl`], which
/// needs no raw mode and behaves under redirection.
pub(crate) const PLAIN_FLAG: &str = "--plain";

/// `summer -c`: resume this project's newest session — fold its journal in
/// before the first turn, so continuing where you left off is one flag rather
/// than a restart plus an id copied out of `/sessions`.
pub(crate) const CONTINUE_FLAG: &str = "--continue";
pub(crate) const CONTINUE_FLAG_SHORT: &str = "-c";

/// Picks the provider by id (see `provider::ProviderId` for the
/// full registry); an unrecognized value refuses to start rather than
/// silently falling back, since typing a flag is an immediate, correctable
/// mistake in a way a stale stored preference is not.
pub(crate) const PROVIDER_FLAG: &str = "--provider";

/// Overrides the selected provider's default model.
pub(crate) const MODEL_FLAG: &str = "--model";

/// Sets the reasoning effort for this session, over the stored preference. An
/// effort sweep on a benchmark needs it per run, without editing a config file.
pub(crate) const EFFORT_FLAG: &str = "--effort";

/// Names the model the `advise` tool consults, as `<provider>/<model>`, over
/// the config's `advisor` entry. A benchmark arm needs it per run; an unknown
/// provider or a missing credential refuses to start, as `--provider` does.
pub(crate) const ADVISOR_FLAG: &str = "--advisor";

/// Asks for summarized thinking text, so the journal records what the model
/// reasoned about rather than only the signature. Thinking is billed either
/// way; this is what makes a run's thinking readable afterwards.
pub(crate) const SHOW_THINKING_FLAG: &str = "--show-thinking";

/// Raises or lowers how many model round-trips one turn may take before it
/// stops with a limit. A long unattended task, such as a benchmark run, needs
/// more than the default an interactive turn gets.
pub(crate) const MAX_TURNS_FLAG: &str = "--max-turns";

/// Raises or lowers how many tool calls one model round-trip may make.
pub(crate) const MAX_TOOL_CALLS_FLAG: &str = "--max-tool-calls";

/// Caps the wall-clock seconds one turn may take before stopping with a limit.
pub(crate) const TIME_LIMIT_FLAG: &str = "--time-limit";

/// How much the session may do without asking: `plan`, `ask`, `default`, or
/// `full`. See [`crate::mode`]; an unrecognized value refuses to start, the
/// same way `--provider` does, because a mode misread as the default is the
/// difference between a read-only session and one that edits.
pub(crate) const MODE_FLAG: &str = "--mode";

/// Keybindings style override: `emacs` (default) or `vim`.
pub(crate) const KEYMAP_FLAG: &str = "--keymap";

/// Print the usage text and exit.
pub(crate) const HELP_FLAG: &str = "--help";
pub(crate) const HELP_FLAG_SHORT: &str = "-h";

/// Print the version and exit.
pub(crate) const VERSION_FLAG: &str = "--version";
pub(crate) const VERSION_FLAG_SHORT: &str = "-V";

/// Every flag that stands alone: present or absent, nothing after it.
const PRESENCE_FLAGS: &[&str] = &[
    CONTINUE_FLAG,
    CONTINUE_FLAG_SHORT,
    GOAL_FLAG,
    HELP_FLAG,
    HELP_FLAG_SHORT,
    PLAIN_FLAG,
    PRINT_FLAG,
    PRINT_FLAG_SHORT,
    SHOW_THINKING_FLAG,
    VERSION_FLAG,
    VERSION_FLAG_SHORT,
];

/// Every flag followed by exactly one value. The scan consumes the value with
/// its flag, so a value is never mistaken for an unknown flag.
const VALUE_FLAGS: &[&str] = &[
    ADVISOR_FLAG,
    EFFORT_FLAG,
    FORMAT_FLAG,
    KEYMAP_FLAG,
    MAX_TOOL_CALLS_FLAG,
    MAX_TURNS_FLAG,
    MODE_FLAG,
    MODEL_FLAG,
    PROVIDER_FLAG,
    TIME_LIMIT_FLAG,
];

// ========================================================================
// Data Structures
// ========================================================================

/// The session flags, as the command line gave them. The values are unparsed:
/// what a bad `--mode` or `--provider` means is for the code that reads it to
/// say, next to the stored preference it overrides.
#[derive(Debug, Default)]
pub(crate) struct Args {
    /// `--advisor <provider>/<model>`, unparsed.
    pub(crate) advisor: Option<String>,
    /// `-c`: continue this project's newest session.
    pub(crate) continue_session: bool,
    pub(crate) effort: Option<String>,
    pub(crate) keymap: Option<String>,
    pub(crate) max_tool_calls: Option<String>,
    pub(crate) max_turns: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) plain: bool,
    pub(crate) provider: Option<String>,
    pub(crate) show_thinking: bool,
    pub(crate) time_limit: Option<String>,
}

/// What the command line asked for, resolved before anything else is read.
#[derive(Debug)]
pub(crate) enum Requested {
    /// Print the usage text; the caller exits successfully.
    Help,
    /// Start a session, interactive or headless as the flags say.
    Run(Box<Args>),
    /// Print the version; the caller exits successfully.
    Version,
}

// ========================================================================
// Functions
// ========================================================================

/// Resolve what the command line asked for, rejecting anything the binary
/// does not recognize and missing values for flags that take one.
///
/// The walk consumes the token after a value flag with the flag itself, so a
/// value is never read as a flag. The one prompt token that may follow
/// [`PRINT_FLAG`] does not start with `-` by construction -- a dash-leading
/// token there is a flag by `PrintRequest`'s own rule, and the prompt arrives
/// from stdin instead -- so prompt words fall through the scan as plain text.
/// Help and version return wherever they appear: a user who typed `--help`
/// after three other flags has not changed their mind. A flag given twice keeps
/// its last value. The headless flags are [`crate::print`]'s to read.
pub(crate) fn resolve_request(args: &[String]) -> Result<Requested, String> {
    let mut parsed = Args::default();
    // Index 0 is the program name, not an argument.
    let mut at = 1;
    while at < args.len() {
        let arg = args[at].as_str();
        if arg == HELP_FLAG || arg == HELP_FLAG_SHORT {
            return Ok(Requested::Help);
        }
        if arg == VERSION_FLAG || arg == VERSION_FLAG_SHORT {
            return Ok(Requested::Version);
        }
        if VALUE_FLAGS.contains(&arg) {
            let Some(value) = args.get(at + 1).cloned() else {
                return Err(format!("{arg} expects a value after it"));
            };
            match arg {
                ADVISOR_FLAG => parsed.advisor = Some(value),
                EFFORT_FLAG => parsed.effort = Some(value),
                KEYMAP_FLAG => parsed.keymap = Some(value),
                MAX_TOOL_CALLS_FLAG => parsed.max_tool_calls = Some(value),
                MAX_TURNS_FLAG => parsed.max_turns = Some(value),
                MODE_FLAG => parsed.mode = Some(value),
                MODEL_FLAG => parsed.model = Some(value),
                PROVIDER_FLAG => parsed.provider = Some(value),
                TIME_LIMIT_FLAG => parsed.time_limit = Some(value),
                _ => {}
            }
            at += 2;
        } else if !arg.starts_with('-') || PRESENCE_FLAGS.contains(&arg) {
            match arg {
                CONTINUE_FLAG | CONTINUE_FLAG_SHORT => parsed.continue_session = true,
                PLAIN_FLAG => parsed.plain = true,
                SHOW_THINKING_FLAG => parsed.show_thinking = true,
                _ => {}
            }
            at += 1;
        } else {
            return Err(format!(
                "unknown flag `{arg}`; run {HELP_FLAG} for the accepted list"
            ));
        }
    }
    Ok(Requested::Run(Box::new(parsed)))
}

/// The usage text, spelled from the flag constants so the wording cannot drift
/// from what the scan accepts (the test below holds it to exactly that).
pub(crate) fn usage_text() -> String {
    let lines = vec![
        "summer: an agentic coding assistant for the terminal".to_string(),
        String::new(),
        "Usage:".to_string(),
        "  summer [flags]                  interactive session, the default".to_string(),
        format!(
            "  summer {PRINT_FLAG_SHORT} <prompt> [flags]    one headless turn, exit when it ends"
        ),
        String::new(),
        "Session:".to_string(),
        usage_line(
            &format!("{CONTINUE_FLAG_SHORT}, {CONTINUE_FLAG}"),
            "resume this project's newest session",
        ),
        usage_line(
            &format!("{MODE_FLAG} <plan|ask|default|full>"),
            "how much the session may do without asking",
        ),
        usage_line(PLAIN_FLAG, "the plain line loop instead of the TUI"),
        usage_line(
            &format!("{MAX_TURNS_FLAG} <n>"),
            "model round-trips one turn may take",
        ),
        usage_line(
            &format!("{MAX_TOOL_CALLS_FLAG} <n>"),
            "tool calls one round-trip may make",
        ),
        usage_line(
            &format!("{TIME_LIMIT_FLAG} <seconds>"),
            "wall-clock seconds one turn may take",
        ),
        String::new(),
        "Model:".to_string(),
        usage_line(
            &format!("{PROVIDER_FLAG} <id>"),
            "provider for this session",
        ),
        usage_line(
            &format!("{MODEL_FLAG} <name>"),
            "override the provider's default model",
        ),
        usage_line(
            &format!("{EFFORT_FLAG} <low|medium|high|xhigh|max>"),
            "reasoning effort for this session",
        ),
        usage_line(SHOW_THINKING_FLAG, "record the model's thinking as text"),
        usage_line(
            &format!("{ADVISOR_FLAG} <provider>/<model>"),
            "the model the `advise` tool consults",
        ),
        usage_line(&format!("{KEYMAP_FLAG} <emacs|vim>"), "input editor keymap"),
        String::new(),
        "Headless, with --print:".to_string(),
        usage_line(
            &format!("{PRINT_FLAG_SHORT}, {PRINT_FLAG} [prompt]"),
            "one prompt in, one answer out",
        ),
        usage_line(
            &format!("{FORMAT_FLAG} <text|json|stream-json>"),
            "shape of the answer on stdout",
        ),
        usage_line(GOAL_FLAG, "keep working until the model's plan closes"),
        String::new(),
        usage_line(
            &format!("{HELP_FLAG_SHORT}, {HELP_FLAG}"),
            "print this text and exit",
        ),
        usage_line(
            &format!("{VERSION_FLAG_SHORT}, {VERSION_FLAG}"),
            "print the version and exit",
        ),
        String::new(),
        format!("The prompt may also arrive on stdin: summer {PRINT_FLAG_SHORT} < task.md"),
    ];
    lines.join("\n")
}

/// One aligned usage line: the flag spellings, then the description.
fn usage_line(spelling: &str, description: &str) -> String {
    format!("  {spelling:<34} {description}")
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn an_unknown_flag_is_rejected_not_swallowed() {
        // Swallowed, a typo like this would start a session without a word
        // that the flag the user meant never applied.
        let error = resolve_request(&args(&["summer", "--plian"])).unwrap_err();
        assert!(error.contains("--plian"), "{error}");
        assert!(error.contains("unknown flag"), "{error}");
    }

    #[test]
    fn a_value_flag_without_its_value_is_rejected() {
        // Read as absent, the session would run with the stored default,
        // silently ignoring the flag entirely.
        let error = resolve_request(&args(&["summer", "--provider"])).unwrap_err();
        assert!(error.contains("expects a value"), "{error}");
    }

    #[test]
    fn a_value_is_taken_with_its_flag_even_when_it_looks_like_one() {
        let Ok(Requested::Run(parsed)) = resolve_request(&args(&[
            "summer",
            "--model",
            "--plain",
            "-c",
            "--provider",
            "openai",
        ])) else {
            panic!("the flags are all known");
        };
        assert_eq!(parsed.model.as_deref(), Some("--plain"));
        assert!(!parsed.plain, "`--plain` was --model's value, not a flag");
        assert!(parsed.continue_session);
        assert_eq!(parsed.provider.as_deref(), Some("openai"));
    }

    #[test]
    fn help_and_version_win_wherever_they_appear() {
        assert!(matches!(
            resolve_request(&args(&["summer", "--plain", "--help"])),
            Ok(Requested::Help)
        ));
        assert!(matches!(
            resolve_request(&args(&["summer", "-V"])),
            Ok(Requested::Version)
        ));
    }

    #[test]
    fn the_headless_prompt_reads_as_plain_text() {
        // Prompt words carry no dash and are not flags; a dash-leading token
        // after --print is a flag by PrintRequest's rule, so it is scanned as
        // one here too.
        assert!(matches!(
            resolve_request(&args(&[
                "summer",
                "-p",
                "fix",
                "the",
                "bug",
                "--output-format",
                "json"
            ])),
            Ok(Requested::Run(_))
        ));
    }

    #[test]
    fn usage_text_names_every_flag_the_scan_accepts() {
        // A flag missing from the usage text is a flag a user cannot discover;
        // the registry and the text must move together.
        let text = usage_text();
        for flag in PRESENCE_FLAGS.iter().chain(VALUE_FLAGS) {
            assert!(text.contains(flag), "usage text is missing {flag}");
        }
    }

    #[test]
    fn time_limit_flag_takes_its_seconds_value() {
        let Ok(Requested::Run(parsed)) = resolve_request(&args(&["summer", "--time-limit", "900"]))
        else {
            panic!("--time-limit with a value should parse");
        };
        assert_eq!(parsed.time_limit.as_deref(), Some("900"));
    }
}
