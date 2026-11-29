//! The `advise` tool: ask a second, stronger model for a design or a diagnosis,
//! once, from a brief the harness built.
//!
//! **The advisor is reached through a seam, for the reason `subagent` is.**
//! Consulting it needs a provider, and this crate cannot build one; the frontend
//! supplies an [`AdviceRunner`] or the tool is not offered at all. A version that
//! answered without consulting anything would hand a cheap model its own
//! question back as expert advice, which is worse than no tool.
//!
//! **The brief is not the model's to write.** A cheap model's summary of its own
//! session leaves out exactly what a diagnosis rests on, so the engine replaces
//! the `brief` and `files` arguments with what the session's history records
//! before the call is journaled (see `docs/ADVISOR.md`). What this tool adds is
//! the part that needs the broker: the structure of those files, read through
//! it and reduced to their skeletons, so the advisor sees signatures and layout
//! at a fraction of the source.
//!
//! The advisor has no tools and answers in one turn. That is the cost guard: an
//! advisor that could explore would be a second agent loop with a growing
//! context of its own, which is the spend this tool exists to avoid.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use journal::Outcome;
use sandbox::{ToolCx, resolve};
use serde_json::Value;

use crate::tool::{Tool, ToolSpec};

// ========================================================================
// Constants
// ========================================================================

const ADVISE_SCHEMA: &str = include_str!("../tools/advise.json");

/// The argument the model asks its question in.
const QUESTION_ARG: &str = "question";

/// The argument the engine writes the session's brief into.
const BRIEF_ARG: &str = "brief";

/// The argument the engine writes the session's files into.
const FILES_ARG: &str = "files";

/// The most skeleton text one consult carries, in bytes (about 6K tokens).
///
/// The brief's target is 10K to 20K tokens in all, and the skeletons are the
/// part that grows with the repository rather than with the session. The files
/// arrive most recent first, so a cut drops the ones the session touched
/// longest ago.
const SKELETON_BUDGET_BYTES: usize = 24 * 1024;

/// How long one consult may take.
///
/// **Not the dispatcher's two minutes.** A frontier model at `medium` effort
/// thinks before it writes, and a long brief on a slow provider can take
/// several minutes; a consult killed at the default cap is a frontier call paid
/// for and thrown away.
const ADVISE_TIMEOUT: Duration = Duration::from_secs(600);

/// The heading the skeletons go under.
const STRUCTURE_HEADING: &str = "## Structure of the files involved";

/// The heading the executor's question goes under.
const QUESTION_HEADING: &str = "## The question";

// ========================================================================
// Traits
// ========================================================================

/// Asks the advisor model one question and returns its answer.
///
/// The frontend implements this, because building a provider needs a
/// credential and a transport this crate has neither of. The runner is also
/// what reports the advisor's spend, since only it sees the provider's usage.
#[async_trait]
pub trait AdviceRunner: Send + Sync {
    /// Send `prompt` to the advisor as one turn and return its visible answer.
    ///
    /// `Err` is the consult failing to happen: no response, a transport error,
    /// an empty answer. The tool reports it as an error, so the executor never
    /// mistakes a failed consult for advice to follow.
    async fn advise(&self, prompt: &str) -> Result<String, String>;
}

// ========================================================================
// Data Structures
// ========================================================================

/// Consult the advisor model with the session's brief and a question.
pub struct AdviseTool {
    runner: Arc<dyn AdviceRunner>,
    spec: ToolSpec,
}

// ========================================================================
// AdviseTool Implementations
// ========================================================================

impl AdviseTool {
    pub fn new(runner: Arc<dyn AdviceRunner>) -> Self {
        Self {
            runner,
            spec: ToolSpec::load(ADVISE_SCHEMA),
        }
    }
}

#[async_trait]
impl Tool for AdviseTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn timeout(&self, _args: &Value) -> Option<Duration> {
        Some(ADVISE_TIMEOUT)
    }

    async fn call(&self, args: Value, cx: &ToolCx) -> Outcome {
        let Some(question) = args.get(QUESTION_ARG).and_then(Value::as_str) else {
            return Outcome::Err {
                message: "advise requires a `question` string".into(),
            };
        };
        let brief = args
            .get(BRIEF_ARG)
            .and_then(Value::as_str)
            .unwrap_or_default();
        let files: Vec<&str> = args
            .get(FILES_ARG)
            .and_then(Value::as_array)
            .map(|files| files.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let structure = skeletons(cx, &files).await;
        let prompt = compose_prompt(brief, &structure, question);
        match self.runner.advise(&prompt).await {
            Ok(advice) => Outcome::Ok { content: advice },
            // An error, never an empty `Ok`: advice that never arrived must not
            // read as an advisor with nothing to say.
            Err(message) => Outcome::Err {
                message: format!("the advisor did not answer: {message}"),
            },
        }
    }
}

// ========================================================================
// Functions
// ========================================================================

/// The advisor's prompt: the brief, the structure, then the question.
///
/// The question goes last because it is the part that changes on every
/// consult; everything before it is the most cacheable prefix the session has.
fn compose_prompt(brief: &str, structure: &str, question: &str) -> String {
    let mut prompt = String::new();
    if !brief.is_empty() {
        prompt.push_str(brief.trim_end());
        prompt.push_str("\n\n");
    }
    if !structure.is_empty() {
        prompt.push_str(STRUCTURE_HEADING);
        prompt.push_str("\n\n");
        prompt.push_str(structure);
    }
    prompt.push_str(QUESTION_HEADING);
    prompt.push_str("\n\n");
    prompt.push_str(question.trim());
    prompt.push('\n');
    prompt
}

/// The skeleton of each file in `files`, read through the broker, in order,
/// until [`SKELETON_BUDGET_BYTES`] is spent.
///
/// A file the broker refuses or that no longer exists is left out rather than
/// failing the consult: the advisor can still answer from the rest of the
/// brief, and says so when it needs a file it was not shown.
async fn skeletons(cx: &ToolCx, files: &[&str]) -> String {
    let mut out = String::new();
    for path in files {
        let full = resolve(&cx.cwd, Path::new(path));
        let Ok(handle) = cx.broker.read(&full).await else {
            continue;
        };
        let Ok(content) = handle.read_to_string() else {
            continue;
        };
        let skeleton = query::extract_skeleton(Path::new(path), &content);
        let mut block = String::new();
        let _ = write!(block, "### {path}\n\n```\n{}\n```\n\n", skeleton.trim_end());
        let left = SKELETON_BUDGET_BYTES.saturating_sub(out.len());
        if block.len() > left {
            out.push_str(cut(&block, left));
            out.push_str("\n[structure cut here to keep the brief small]\n\n");
            break;
        }
        out.push_str(&block);
    }
    out
}

/// `text` cut to at most `budget` bytes on a char boundary.
fn cut(text: &str, budget: usize) -> &str {
    let mut end = budget.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use std::sync::Mutex;
    use std::time::Instant;

    use sandbox::Broker;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// Records the prompt it was sent, and answers with whatever it was given.
    struct Fake {
        answer: Result<String, String>,
        seen: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl AdviceRunner for Fake {
        async fn advise(&self, prompt: &str) -> Result<String, String> {
            self.seen.lock().expect("lock").push(prompt.to_string());
            self.answer.clone()
        }
    }

    fn fake(answer: Result<String, String>) -> Arc<Fake> {
        Arc::new(Fake {
            answer,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn cx(dir: &tempfile::TempDir) -> ToolCx {
        ToolCx::new(
            Arc::new(Broker::permissive(dir.path().to_path_buf())),
            Arc::from(dir.path()),
            CancellationToken::new(),
            Instant::now(),
        )
    }

    #[tokio::test]
    async fn the_advisor_reads_the_brief_the_structure_and_then_the_question() {
        // The structure has to come from the file on disk, reduced: a prompt
        // that carried the bodies would cost the source's full size per consult,
        // and one that dropped the file would leave the advisor guessing at the
        // signatures it is asked to design against.
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            "pub fn parse(input: &str) -> u32 {\n    let secret_body = 7;\n    secret_body\n}\n",
        )
        .unwrap();
        let runner = fake(Ok("use a two-pass parser".into()));

        let outcome = AdviseTool::new(runner.clone())
            .call(
                json!({
                    "question": "one pass or two?",
                    "brief": "## The task\n\nparse it",
                    "files": ["lib.rs", "gone.rs"],
                }),
                &cx(&dir),
            )
            .await;

        assert!(
            matches!(outcome, Outcome::Ok { ref content } if content == "use a two-pass parser"),
            "got {outcome:?}"
        );
        let prompt = runner.seen.lock().expect("lock")[0].clone();
        let task = prompt.find("parse it").expect("the brief");
        let signature = prompt.find("pub fn parse").expect("the skeleton");
        let question = prompt.find("one pass or two?").expect("the question");
        assert!(task < signature && signature < question, "{prompt}");
        assert!(
            !prompt.contains("secret_body"),
            "bodies are elided: {prompt}"
        );
        assert!(!prompt.contains("gone.rs"), "a missing file is left out");
    }

    #[tokio::test]
    async fn a_consult_that_failed_is_an_error_not_advice() {
        let dir = tempfile::TempDir::new().unwrap();
        let outcome = AdviseTool::new(fake(Err("429 from the advisor".into())))
            .call(json!({"question": "why does it hang?"}), &cx(&dir))
            .await;

        assert!(
            matches!(outcome, Outcome::Err { ref message } if message.contains("429")),
            "got {outcome:?}"
        );
    }

    #[tokio::test]
    async fn a_call_with_no_question_is_refused_before_anything_is_paid_for() {
        let dir = tempfile::TempDir::new().unwrap();
        let runner = fake(Ok("unreachable".into()));
        let outcome = AdviseTool::new(runner.clone())
            .call(json!({"brief": "everything"}), &cx(&dir))
            .await;

        assert!(matches!(outcome, Outcome::Err { .. }), "got {outcome:?}");
        assert!(runner.seen.lock().expect("lock").is_empty());
    }
}
