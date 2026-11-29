//! Background shell jobs: started by `shell` with `background: true`, read by
//! `shell_output`.
//!
//! **Waiting is what a blocking shell makes the model do.** A test suite that
//! runs for ten minutes holds the whole turn for ten minutes, and the model can
//! neither write the next piece of code nor run a second suite on another core
//! while it does. A job lets the call return at once and the model come back
//! for the result when it has something to do with it.
//!
//! The job is authorized inside the `shell` call, so the permission prompt and
//! its journal record land where the model asked for the command. What the job
//! printed reaches the journal when `shell_output` reads it, as that call's
//! result, which keeps a replayed session's tool results the ones the model saw.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use journal::Outcome;
use sandbox::{AuthorizedCommand, ToolCx};
use serde_json::Value;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::command::finish;
use crate::tool::{Concurrency, Tool, ToolSpec};

// ========================================================================
// Constants
// ========================================================================

const SHELL_OUTPUT_SCHEMA: &str = include_str!("../tools/shell_output.json");

/// The most jobs running at once. Enough for a suite per core on an ordinary
/// machine, and a ceiling on a loop that starts a job per iteration.
const MAX_RUNNING_JOBS: usize = 8;

/// The longest one `shell_output` call waits for a job to finish.
const MAX_WAIT: Duration = Duration::from_secs(600);

/// What the dispatcher's deadline for a `shell_output` call adds to its wait,
/// so the wait ends on its own rather than being cut off as a timeout.
const WAIT_SLACK: Duration = Duration::from_secs(10);

/// The argument naming the job to read.
const JOB_ARG: &str = "job";

/// The argument naming how long to wait for it.
const WAIT_ARG: &str = "wait_secs";

// ========================================================================
// Data Structures
// ========================================================================

/// The jobs one session has started.
///
/// Dropping the table cancels every job still running, and cancelling a job
/// kills its child: a background test suite must not outlive the session that
/// started it.
pub(crate) struct Jobs {
    cancel: CancellationToken,
    table: Mutex<BTreeMap<u32, Job>>,
}

/// One started job: when it began, and its outcome once it has one.
struct Job {
    done: watch::Receiver<Option<Outcome>>,
    started: Instant,
}

/// Read what a background job printed, waiting for it to finish if asked.
pub struct ShellOutput {
    jobs: Arc<Jobs>,
    spec: ToolSpec,
}

// ========================================================================
// Jobs Implementations
// ========================================================================

impl Jobs {
    pub(crate) fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            table: Mutex::new(BTreeMap::new()),
        }
    }

    /// Run an authorized `program` in the background for at most `limit`, and
    /// return the id `shell_output` reads it by.
    ///
    /// Ids count up from 1 and are never reused, so a stale id names the job it
    /// always named rather than whichever job took its slot.
    pub(crate) fn start(
        &self,
        program: &str,
        handle: AuthorizedCommand,
        limit: Duration,
    ) -> Result<u32, Outcome> {
        let mut table = self
            .table
            .lock()
            .expect("the job table lock is not poisoned");
        let running = table
            .values()
            .filter(|job| job.done.borrow().is_none())
            .count();
        if running >= MAX_RUNNING_JOBS {
            return Err(Outcome::Err {
                message: format!(
                    "{running} background jobs are already running; read one with \
                     `shell_output` before starting another"
                ),
            });
        }
        let id = u32::try_from(table.len() + 1).expect("fewer than u32::MAX jobs");
        let (sender, done) = watch::channel(None);
        let cancel = self.cancel.child_token();
        let program = program.to_string();
        // Dropped on timeout, which drops the handle, which kills the child.
        tokio::spawn(async move {
            let outcome = tokio::time::timeout(limit, finish(&program, handle, &cancel))
                .await
                .unwrap_or_else(|_| Outcome::Err {
                    message: format!(
                        "stopped after {}s, the most a background job may run",
                        limit.as_secs()
                    ),
                });
            // A closed channel means the table is gone and nobody will ask.
            let _ = sender.send(Some(outcome));
        });
        table.insert(
            id,
            Job {
                done,
                started: Instant::now(),
            },
        );
        Ok(id)
    }

    /// Job `id`'s outcome, after waiting up to `wait` for it to finish, or a
    /// note that it is still running.
    async fn output(&self, id: u32, wait: Duration, cancel: &CancellationToken) -> Outcome {
        let Some((mut done, started)) = self
            .table
            .lock()
            .expect("the job table lock is not poisoned")
            .get(&id)
            .map(|job| (job.done.clone(), job.started))
        else {
            return Outcome::Err {
                message: format!("no background job {id}"),
            };
        };
        tokio::select! {
            () = cancel.cancelled() => {}
            _ = tokio::time::timeout(wait, done.wait_for(Option::is_some)) => {}
        }
        let finished = done.borrow().clone();
        finished.unwrap_or_else(|| Outcome::Ok {
            content: format!(
                "[job {id} still running after {}s]\n",
                started.elapsed().as_secs()
            ),
        })
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

// ========================================================================
// ShellOutput Implementations
// ========================================================================

impl ShellOutput {
    pub(crate) fn new(jobs: Arc<Jobs>) -> Self {
        Self {
            jobs,
            spec: ToolSpec::load(SHELL_OUTPUT_SCHEMA),
        }
    }

    fn wait(args: &Value) -> Duration {
        args.get(WAIT_ARG)
            .and_then(Value::as_u64)
            .map_or(Duration::ZERO, |secs| {
                Duration::from_secs(secs).min(MAX_WAIT)
            })
    }
}

#[async_trait]
impl Tool for ShellOutput {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, cx: &ToolCx) -> Outcome {
        let Some(id) = args
            .get(JOB_ARG)
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
        else {
            return Outcome::Err {
                message: format!("expected an integer `{JOB_ARG}` argument"),
            };
        };
        self.jobs.output(id, Self::wait(&args), &cx.cancel).await
    }

    /// Reading a job changes nothing, so reads of two jobs wait side by side.
    fn concurrency(&self) -> Concurrency {
        Concurrency::Parallel
    }

    fn timeout(&self, args: &Value) -> Option<Duration> {
        Some(Self::wait(args) + WAIT_SLACK)
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use sandbox::Broker;
    use serde_json::json;

    use super::*;
    use crate::command::authorize;

    fn cx(dir: &tempfile::TempDir) -> ToolCx {
        ToolCx::new(
            Arc::new(Broker::permissive(dir.path().to_path_buf())),
            Arc::from(dir.path()),
            CancellationToken::new(),
            Instant::now(),
        )
    }

    async fn start(jobs: &Jobs, cx: &ToolCx, script: &str, limit: Duration) -> u32 {
        let args = ["-c".to_string(), script.to_string()];
        let handle = authorize(cx, "sh", &args).await.expect("permissive broker");
        jobs.start("sh", handle, limit)
            .expect("under the running cap")
    }

    #[tokio::test]
    async fn a_job_is_running_until_it_finishes_and_then_reports_its_output() {
        // The two answers a read can give. A read that blocks on an unfinished
        // job is the blocking shell again; one that never sees the result
        // leaves the model polling forever.
        let dir = tempfile::TempDir::new().unwrap();
        let cx = cx(&dir);
        let jobs = Arc::new(Jobs::new());
        let id = start(&jobs, &cx, "sleep 1; echo done", MAX_WAIT).await;
        let tool = ShellOutput::new(jobs.clone());

        let early = tool.call(json!({ "job": id }), &cx).await;
        assert!(
            matches!(&early, Outcome::Ok { content } if content.contains("still running")),
            "{early:?}"
        );

        let late = tool.call(json!({ "job": id, "wait_secs": 30 }), &cx).await;
        assert_eq!(
            late,
            Outcome::Ok {
                content: "done\n".into()
            }
        );
    }

    #[tokio::test]
    async fn a_job_past_its_limit_is_stopped() {
        // The limit is the only thing ending a hung background command, since
        // no call is waiting on it for the dispatcher to time out.
        let dir = tempfile::TempDir::new().unwrap();
        let cx = cx(&dir);
        let jobs = Jobs::new();
        let id = start(&jobs, &cx, "sleep 30", Duration::from_millis(100)).await;

        let outcome = jobs.output(id, MAX_WAIT, &cx.cancel).await;
        assert!(
            matches!(&outcome, Outcome::Err { message } if message.contains("stopped after")),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn the_running_cap_refuses_one_job_too_many() {
        // Without it, a loop that starts a job per test file forks the whole
        // suite at once.
        let dir = tempfile::TempDir::new().unwrap();
        let cx = cx(&dir);
        let jobs = Jobs::new();
        for _ in 0..MAX_RUNNING_JOBS {
            start(&jobs, &cx, "sleep 30", MAX_WAIT).await;
        }
        let args = ["-c".to_string(), "true".to_string()];
        let handle = authorize(&cx, "sh", &args).await.unwrap();
        assert!(jobs.start("sh", handle, MAX_WAIT).is_err());
    }

    #[tokio::test]
    async fn an_unknown_job_is_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let jobs = Jobs::new();
        let outcome = jobs.output(7, Duration::ZERO, &cx(&dir).cancel).await;
        assert!(matches!(outcome, Outcome::Err { .. }), "{outcome:?}");
    }
}
