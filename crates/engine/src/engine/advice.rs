//! What the advisor is told about the session: the brief, and the files it
//! names.
//!
//! **The harness writes the brief, not the executor.** A cheap model's summary
//! of its own session is cheap to write and leaves out what a diagnosis rests
//! on, so the engine builds one from history and puts it in the `advise` call's
//! arguments before the call is journaled. The `ToolCall` record therefore
//! holds exactly what the advisor was sent, apart from the file skeletons the
//! tool adds through the broker. See `docs/ADVISOR.md`, section 3.
//!
//! **Most stable first, so a second consult reads a cached prefix.** The task
//! never changes, the plan rarely does, and the list of what was tried only
//! grows at its end; the last failing check is the part that differs between
//! two consults, so it goes last.
//!
//! Pure and synchronous like [`super::transcript`], so every rule here is
//! asserted over a history slice with no provider and no engine in sight.

use std::collections::HashMap;
use std::fmt::Write as _;

use journal::{Block, BlockToolUse, CallId, Outcome};
use serde_json::Value;

use super::transcript::truncate;
use crate::session::{Entry, HistoryEntry};

// ========================================================================
// Constants
// ========================================================================

/// How much of one call's arguments the "tried" list keeps. Enough for a path
/// or a command line; an `edit` carrying a whole file is what this cuts.
const TRIED_ARGS_BUDGET: usize = 160;

/// How many trailing lines of the last failing check the brief carries. The
/// end of a failing build or test run is where the error is; its start is
/// usually the part that passed.
const FAILURE_TAIL_LINES: usize = 50;

/// The most files the brief names, most recently touched first.
const MAX_BRIEF_FILES: usize = 8;

/// The tools whose `Ok` result can still be a failed check: their output ends
/// with the command's exit status (see `tools::reports_failed_exit`).
const COMMAND_TOOLS: &[&str] = &["shell", "shell_output"];

/// The tools whose `path` argument names a file the session worked on.
const FILE_TOOLS: &[&str] = &["read", "edit"];

/// The argument [`FILE_TOOLS`] name their file in.
const PATH_ARG: &str = "path";

// ========================================================================
// Functions
// ========================================================================

/// The brief for an `advise` call: the task, the active plan, what has been
/// tried, and the last failing check, in that order.
///
/// **No tool output except the last failure's tail, and no thinking.** The
/// advisor is paid per input token at frontier rates, and the session's tool
/// output is most of its context; one line per call says what was tried at a
/// fraction of that. Thinking blocks are signed against the request that made
/// them and say what the executor believed, which is the thing in question.
pub(super) fn brief(history: &[HistoryEntry], plan: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(task) = history.iter().find_map(|entry| match &entry.entry {
        Entry::User(text) => Some(text),
        Entry::Model(_) | Entry::Summary(_) | Entry::Tool { .. } => None,
    }) {
        let _ = write!(out, "## The task\n\n{}\n\n", task.trim_end());
    }
    if let Some(plan) = plan {
        let _ = write!(out, "## The active plan\n\n{}\n\n", plan.trim_end());
    }

    let uses = tool_uses(history);
    if !uses.is_empty() {
        out.push_str("## What has been tried\n\n");
        for use_ in &uses {
            let _ = writeln!(
                out,
                "- `{}` {}",
                use_.name,
                truncate(&use_.args.to_string(), TRIED_ARGS_BUDGET)
            );
        }
        out.push('\n');
    }

    let by_call: HashMap<&CallId, &BlockToolUse> =
        uses.iter().map(|use_| (&use_.call, *use_)).collect();
    if let Some((use_, outcome)) = last_failure(history, &by_call) {
        let _ = write!(
            out,
            "## The last failing check\n\n`{}` {}\n\n```\n{}\n```\n\n",
            use_.name,
            truncate(&use_.args.to_string(), TRIED_ARGS_BUDGET),
            tail(outcome)
        );
    }
    out
}

/// The files the session has read or edited, most recently touched first,
/// each once, at most [`MAX_BRIEF_FILES`].
pub(super) fn files_touched(history: &[HistoryEntry]) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for use_ in tool_uses(history).into_iter().rev() {
        if !FILE_TOOLS.contains(&use_.name.as_str()) {
            continue;
        }
        let Some(path) = use_.args.get(PATH_ARG).and_then(Value::as_str) else {
            continue;
        };
        if files.iter().all(|seen| seen != path) {
            files.push(path.to_string());
            if files.len() == MAX_BRIEF_FILES {
                break;
            }
        }
    }
    files
}

/// Whether a call named `name` that ended in `outcome` is a failed check: an
/// error, a refusal, a timeout, or a command that ran and exited non-zero.
pub(super) fn is_failure(name: &str, outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Err { .. } | Outcome::Denied { .. } | Outcome::TimedOut => true,
        Outcome::Ok { content } => {
            COMMAND_TOOLS.contains(&name) && tools::reports_failed_exit(content)
        }
    }
}

/// Every `tool_use` block in history, oldest first.
fn tool_uses(history: &[HistoryEntry]) -> Vec<&BlockToolUse> {
    history
        .iter()
        .filter_map(|entry| match &entry.entry {
            Entry::Model(blocks) => Some(blocks),
            Entry::Summary(_) | Entry::Tool { .. } | Entry::User(_) => None,
        })
        .flatten()
        .filter_map(|block| match block {
            Block::ToolUse(use_) => Some(use_),
            Block::Text { .. } | Block::Thinking(_) => None,
        })
        .collect()
}

/// The newest tool result that [`is_failure`], with the call that produced it.
fn last_failure<'a>(
    history: &'a [HistoryEntry],
    by_call: &HashMap<&CallId, &'a BlockToolUse>,
) -> Option<(&'a BlockToolUse, &'a Outcome)> {
    history.iter().rev().find_map(|entry| {
        let Entry::Tool { call, outcome } = &entry.entry else {
            return None;
        };
        let use_ = by_call.get(call)?;
        is_failure(&use_.name, outcome).then_some((*use_, outcome))
    })
}

/// The last [`FAILURE_TAIL_LINES`] lines of what a failed call said, noting
/// how many came before them.
fn tail(outcome: &Outcome) -> String {
    let text = match outcome {
        Outcome::Ok { content } => content.as_str(),
        Outcome::Err { message } => message.as_str(),
        Outcome::Denied { reason } => reason.as_str(),
        Outcome::TimedOut => "the call timed out",
    };
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let cut = lines.len().saturating_sub(FAILURE_TAIL_LINES);
    let kept = lines[cut..].join("\n");
    if cut == 0 {
        kept
    } else {
        format!("[{cut} earlier lines cut]\n{kept}")
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use journal::BlockThinking;
    use serde_json::json;

    use super::*;

    fn entry(entry: Entry) -> HistoryEntry {
        HistoryEntry {
            entry,
            ids: Vec::new(),
        }
    }

    fn call(id: &str, name: &str, args: Value) -> HistoryEntry {
        entry(Entry::Model(vec![Block::ToolUse(BlockToolUse::new(
            CallId::new(id.into()),
            name.into(),
            args,
        ))]))
    }

    fn result(id: &str, outcome: Outcome) -> HistoryEntry {
        entry(Entry::Tool {
            call: CallId::new(id.into()),
            outcome,
        })
    }

    fn ok(content: &str) -> Outcome {
        Outcome::Ok {
            content: content.into(),
        }
    }

    /// A session that read a file, ran a failing test, and thought about it.
    fn session() -> Vec<HistoryEntry> {
        vec![
            entry(Entry::User("make the parser accept tabs".into())),
            entry(Entry::Model(vec![Block::Thinking(BlockThinking::new(
                "sig-xyz".into(),
                "maybe the lexer is wrong".into(),
            ))])),
            call("t1", "read", json!({"path": "src/lex.rs"})),
            result("t1", ok("fn lex_body_text() {}")),
            call("t2", "shell", json!({"command": "cargo test"})),
            result("t2", ok("test lexes_tabs ... FAILED\n[exit status 101]")),
            call("t3", "read", json!({"path": "src/parse.rs"})),
            result("t3", ok("fn parse_body_text() {}")),
        ]
    }

    #[test]
    fn the_brief_puts_the_stable_sections_first() {
        // The order is the cache: a second consult shares the prefix up to the
        // first section that changed, so the task must lead and the last failure
        // must trail.
        let brief = brief(&session(), Some("1. fix the lexer"));
        let task = brief.find("make the parser accept tabs").expect("task");
        let plan = brief.find("1. fix the lexer").expect("plan");
        let tried = brief.find("## What has been tried").expect("tried");
        let failing = brief.find("## The last failing check").expect("failure");
        assert!(task < plan && plan < tried && tried < failing, "{brief}");
    }

    #[test]
    fn the_brief_carries_no_thinking_and_no_output_but_the_failure() {
        // Tool output is most of a session's context and the advisor pays
        // frontier rates for every token of it; only the failure is evidence.
        let brief = brief(&session(), None);
        assert!(
            !brief.contains("maybe the lexer") && !brief.contains("sig-xyz"),
            "thinking reached the brief: {brief}"
        );
        assert!(
            !brief.contains("lex_body_text") && !brief.contains("parse_body_text"),
            "a passing call's output reached the brief: {brief}"
        );
        assert!(brief.contains("src/parse.rs"), "{brief}");
        let failing = brief.find("## The last failing check").expect("failure");
        assert!(brief[failing..].contains("cargo test"), "{brief}");
        assert!(brief[failing..].contains("FAILED"), "{brief}");
    }

    #[test]
    fn the_failing_check_is_cut_to_its_tail() {
        // A failing build prints thousands of lines and the error is at the end.
        let output: Vec<String> = (0..500).map(|line| format!("line {line}")).collect();
        let history = vec![
            entry(Entry::User("build it".into())),
            call("t1", "shell", json!({"command": "make"})),
            result("t1", ok(&format!("{}\n[exit status 2]", output.join("\n")))),
        ];
        let brief = brief(&history, None);
        assert!(brief.contains("[exit status 2]"), "{brief}");
        assert!(brief.contains("line 499"), "{brief}");
        assert!(!brief.contains("line 100\n"), "{brief}");
        assert!(brief.contains("earlier lines cut"), "{brief}");
    }

    #[test]
    fn a_command_that_exited_zero_is_not_a_failure() {
        // Otherwise every passing test run would be briefed as the failure.
        assert!(!is_failure("shell", &ok("all passed\n")));
        assert!(is_failure("shell", &ok("[exit status 1]")));
        assert!(
            !is_failure("grep", &ok("[exit status 1]")),
            "a grep with no matches exits 1 and has not failed"
        );
        assert!(is_failure("read", &Outcome::TimedOut));
    }

    #[test]
    fn the_files_are_the_newest_first_and_each_once() {
        let mut history = session();
        history.push(call("t4", "edit", json!({"path": "src/lex.rs"})));
        assert_eq!(files_touched(&history), ["src/lex.rs", "src/parse.rs"]);
    }
}
