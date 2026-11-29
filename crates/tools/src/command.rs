//! Running an authorized child, and rendering what it did for the model.
//!
//! **One seam for every exec-based tool.** `grep`, `shell` and `git` all wait
//! here, so all of them honor cancellation and the timeout, surface stderr, and
//! report the exit status: a `git commit` with nothing staged reaches the model
//! as a failure, not as a success with no output. Separate waits would each get
//! a different subset of that right.
//!
//! Capturing, capping and killing belong to [`sandbox::AuthorizedCommand`]
//! rather than here: they are properties of the authorization, not of how a tool
//! chooses to phrase the result. What is left here is the phrasing.

use std::time::{Duration, Instant};

use journal::Outcome;
use sandbox::{AuthorizedCommand, CommandOutcome, CommandOutput, ToolCx};
use tokio_util::sync::CancellationToken;

// ========================================================================
// Constants
// ========================================================================

/// How long a command runs before its result says how long it took.
///
/// **The model cannot budget a cost it never sees.** Without this, a test loop
/// that takes eleven minutes reads exactly like one that takes a second, and the
/// natural next step after a fix is to rerun the whole thing. Below the bar the
/// line is left off, so the common, cheap command carries no noise.
const SLOW_COMMAND: Duration = Duration::from_secs(10);

/// What opens the line a non-zero exit adds to a command's output.
const EXIT_STATUS_PREFIX: &str = "[exit status ";

/// The line a child ended by a signal adds instead of an exit status.
const SIGNAL_DEATH: &str = "[killed by a signal]";

/// The heading that separates a command's stderr from its stdout.
const STDERR_HEADING: &str = "[stderr]";

/// What opens the line a slow command adds to say how long it took.
const TOOK_PREFIX: &str = "[took ";

/// The tools whose `Ok` result can still be a failed command: their output
/// ends with the command's exit status (see [`reports_failed_exit`]).
pub const COMMAND_TOOLS: &[&str] = &["shell", "shell_output"];

/// How many trailing lines of a result [`reports_failed_exit`] reads: the status
/// line, and the `[took Ns]` line that may follow it.
const TRAILER_LINES: usize = 2;

// ========================================================================
// Functions
// ========================================================================

/// Spawn `program` through the broker and run it to completion.
pub(crate) async fn run_command(cx: &ToolCx, program: &str, args: &[String]) -> Outcome {
    match authorize(cx, program, args).await {
        Ok(handle) => finish(program, handle, &cx.cancel).await,
        Err(denied) => denied,
    }
}

/// Ask the broker for `program`, which prompts, journals and spawns it, or the
/// denial as the outcome to report.
///
/// Separate from [`finish`] so a background job is authorized inside the call
/// that asked for it: a permission prompt arriving later, from a task the
/// model has stopped thinking about, would be one the user cannot place.
pub(crate) async fn authorize(
    cx: &ToolCx,
    program: &str,
    args: &[String],
) -> Result<AuthorizedCommand, Outcome> {
    cx.broker
        .exec(program, args)
        .await
        .map_err(|denied| Outcome::Denied {
            reason: denied.reason,
        })
}

/// Run an authorized `program` to completion and render what it did.
pub(crate) async fn finish(
    program: &str,
    handle: AuthorizedCommand,
    cancel: &CancellationToken,
) -> Outcome {
    let started = Instant::now();
    match handle.run(cancel).await {
        Ok(CommandOutcome::Exited(output)) => Outcome::Ok {
            content: format_output(&output, started.elapsed()),
        },
        Ok(CommandOutcome::Interrupted) => Outcome::Err {
            message: "interrupted".into(),
        },
        Err(error) => Outcome::Err {
            message: format!("{program}: {error}"),
        },
    }
}

/// Render a finished command: its output, how it ended, and how long it took
/// when that was at least [`SLOW_COMMAND`].
///
/// **A non-zero exit stays an `Outcome::Ok` carrying its status**, rather than
/// becoming `Outcome::Err`. `Err` holds only a message, so mapping onto it would
/// discard the output in exactly the cases the model most needs it: a failing
/// `cargo test` exits 101 and its entire value is in what it printed. `rg`
/// exiting 1 for "no matches" is not an error either. The status is reported as a
/// fact and the model judges it.
fn format_output(output: &CommandOutput, elapsed: Duration) -> String {
    let mut content = String::from_utf8_lossy(&output.stdout.bytes).into_owned();
    if !output.stderr.bytes.is_empty() {
        push_section(&mut content, STDERR_HEADING);
        content.push_str(&String::from_utf8_lossy(&output.stderr.bytes));
    }
    if !output.success() {
        let status = match output.code {
            Some(code) => format!("{EXIT_STATUS_PREFIX}{code}]"),
            None => SIGNAL_DEATH.to_string(),
        };
        push_section(&mut content, &status);
    }
    if elapsed >= SLOW_COMMAND {
        push_section(
            &mut content,
            &format!("{TOOK_PREFIX}{}s]", elapsed.as_secs()),
        );
    }
    content
}

/// Whether a command result rendered by `format_output` says the command
/// failed: a non-zero exit or a death by signal.
///
/// **Here, beside the wording it reads, so the two cannot drift.** A failing
/// command is an `Outcome::Ok` (see `format_output` for why), so a caller that
/// needs to tell a failed check from a passing one, as the engine does when it
/// briefs an advisor, has only this text to go on. Only the trailer is read: a
/// command whose own output quotes an exit status has not failed for it.
pub fn reports_failed_exit(content: &str) -> bool {
    trailer(content).any(|line| line.starts_with(EXIT_STATUS_PREFIX) || line == SIGNAL_DEATH)
}

/// The code a failed command's trailer names: `Some(1)` for `[exit status 1]`.
/// `None` for a command that succeeded, and for one killed by a signal, which
/// ended without a code.
pub fn failed_exit_code(content: &str) -> Option<i32> {
    trailer(content).find_map(|line| {
        line.strip_prefix(EXIT_STATUS_PREFIX)?
            .strip_suffix(']')?
            .parse()
            .ok()
    })
}

/// Whether `line` is one `format_output` added rather than one the command
/// printed: the stderr heading, the exit status, a death by signal, or the
/// time taken. A reader looking for what went wrong skips these, since the
/// status they carry is already on the row that shows the command.
pub fn is_annotation_line(line: &str) -> bool {
    line == STDERR_HEADING
        || line == SIGNAL_DEATH
        || line.starts_with(EXIT_STATUS_PREFIX)
        || (line.starts_with(TOOK_PREFIX) && line.ends_with(']'))
}

/// The lines a status trailer can be on, last first.
fn trailer(content: &str) -> impl Iterator<Item = &str> {
    content.lines().rev().take(TRAILER_LINES)
}

fn push_section(content: &mut String, heading: &str) {
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(heading);
    content.push('\n');
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use sandbox::CapturedStream;

    use super::*;

    fn output(code: Option<i32>, stdout: &str, stderr: &str) -> CommandOutput {
        CommandOutput {
            code,
            stderr: CapturedStream {
                bytes: stderr.as_bytes().to_vec(),
                elided: 0,
            },
            stdout: CapturedStream {
                bytes: stdout.as_bytes().to_vec(),
                elided: 0,
            },
        }
    }

    #[test]
    fn a_failing_command_reports_its_status_and_keeps_its_output() {
        // The `git commit` with nothing staged: it exits 1 and explains itself
        // on stderr. Reporting this as a bare success with empty content is what
        // let the model believe the commit landed.
        let rendered = format_output(&output(Some(1), "", "nothing to commit\n"), Duration::ZERO);
        assert!(rendered.contains("nothing to commit"), "{rendered}");
        assert!(rendered.contains("exit status 1"), "{rendered}");
    }

    #[test]
    fn a_failure_is_read_from_the_trailer_and_not_from_the_output() {
        // A slow failing build puts `[took Ns]` after its status, which a check
        // of the last line alone would miss; a passing `grep` over a log that
        // quotes an exit status is not a failure of its own.
        let slow = format_output(&output(Some(101), "test failed\n", ""), SLOW_COMMAND);
        assert!(reports_failed_exit(&slow), "{slow}");
        assert_eq!(failed_exit_code(&slow), Some(101), "{slow}");
        let killed = format_output(&output(None, "partial\n", ""), Duration::ZERO);
        assert!(reports_failed_exit(&killed), "{killed}");
        assert_eq!(failed_exit_code(&killed), None, "a signal names no code");
        let quoted = format_output(
            &output(Some(0), "[exit status 2]\nline\nline\n", ""),
            Duration::ZERO,
        );
        assert!(!reports_failed_exit(&quoted), "{quoted}");
    }

    #[test]
    fn a_successful_command_is_just_its_output() {
        // No status noise on the common path, or every result carries a line the
        // model has to learn to ignore.
        assert_eq!(
            format_output(
                &output(Some(0), "ok\n", ""),
                SLOW_COMMAND - Duration::from_millis(1)
            ),
            "ok\n"
        );
    }

    #[test]
    fn a_signal_death_is_not_success() {
        // `code` is `None` when a signal ended the child; treating "no code" as
        // zero would report an OOM-killed build as a clean run.
        let rendered = format_output(&output(None, "partial\n", ""), Duration::ZERO);
        assert!(rendered.contains("killed by a signal"), "{rendered}");
    }

    #[test]
    fn a_slow_command_says_how_long_it_took() {
        // A full test suite rerun after every fix is what made one benchmark
        // session spend 73% of its time in tools: nothing in the result told
        // the model the last run had cost eleven minutes.
        let rendered = format_output(&output(Some(0), "ok\n", ""), Duration::from_secs(673));
        assert_eq!(rendered, "ok\n[took 673s]\n");
    }
}
