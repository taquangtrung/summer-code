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
use sandbox::{CommandOutcome, CommandOutput, ToolCx};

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

// ========================================================================
// Functions
// ========================================================================

/// Spawn `program` through the broker and run it to completion.
pub(crate) async fn run_command(cx: &ToolCx, program: &str, args: &[String]) -> Outcome {
    let handle = match cx.broker.exec(program, args).await {
        Ok(handle) => handle,
        Err(denied) => {
            return Outcome::Denied {
                reason: denied.reason,
            };
        }
    };
    let started = Instant::now();
    match handle.run(&cx.cancel).await {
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
        push_section(&mut content, "[stderr]");
        content.push_str(&String::from_utf8_lossy(&output.stderr.bytes));
    }
    if !output.success() {
        let status = match output.code {
            Some(code) => format!("[exit status {code}]"),
            None => "[killed by a signal]".to_string(),
        };
        push_section(&mut content, &status);
    }
    if elapsed >= SLOW_COMMAND {
        push_section(&mut content, &format!("[took {}s]", elapsed.as_secs()));
    }
    content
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
