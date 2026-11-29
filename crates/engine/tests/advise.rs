//! The engine's half of the `advise` tool: the brief it writes into the call,
//! the advice it keeps in front of the model, the advisor spend it books, and
//! the nudge it gives a model that keeps failing.
//!
//! The advisor itself is a fake [`AdviceRunner`]; the tool, the dispatcher, the
//! broker, and the journal are real, so what is asserted is what a session on
//! a live advisor would journal.

// Test-fixture fs (staging a temp root), not agent-driven work.
#![allow(clippy::disallowed_methods)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use journal::{CallId, JournalSink, Record, RecordKind, StopReason, Usage};
use provider::{
    MockProvider, Provider, ProviderError, ScriptedTurn, StreamEvent, ToolCallStart, TurnBlock,
    TurnEnd, TurnRequest,
};
use sandbox::Broker;
use summer_engine::{AdvisedRun, ContextManager, Engine, EngineBuilder, Limits};
use tools::{AdviceRunner, Builtin, Dispatcher, ToolSource};

// ========================================================================
// Constants
// ========================================================================

/// What the fake advisor answers.
const ADVICE: &str = "Parse in two passes: tokens first, then the tree.";

/// What the fake advisor reports writing on each consult.
const ADVISOR_OUTPUT: u32 = 1_600;

/// The task every test's session opens with.
const TASK: &str = "make the parser accept tabs";

/// What the stuck nudge says, enough of it to find it in the journal.
const NUDGE_MARK: &str = "call `advise`";

// ========================================================================
// Data Structures
// ========================================================================

#[derive(Clone, Default)]
struct CapturingSink {
    records: Arc<Mutex<Vec<Record>>>,
}

/// An advisor that answers [`ADVICE`] and reports its spend the way the CLI's
/// runner does, on the channel the engine drains.
struct FakeAdvisor {
    spent: Mutex<Sender<AdvisedRun>>,
}

/// A [`MockProvider`] that keeps the text of every request it was sent.
struct Recording {
    inner: MockProvider,
    requests: Arc<Mutex<Vec<String>>>,
}

// ========================================================================
// Implementations
// ========================================================================

impl CapturingSink {
    fn records(&self) -> Vec<Record> {
        self.records.lock().expect("sink lock").clone()
    }

    /// The text of every `UserMessage` the session journaled.
    fn user_messages(&self) -> Vec<String> {
        self.records()
            .into_iter()
            .filter_map(|record| match record.kind {
                RecordKind::UserMessage { text } => Some(text),
                _ => None,
            })
            .collect()
    }
}

impl JournalSink for CapturingSink {
    fn append(&mut self, record: &Record) -> std::io::Result<()> {
        self.records.lock().expect("sink lock").push(record.clone());
        Ok(())
    }
}

#[async_trait]
impl AdviceRunner for FakeAdvisor {
    async fn advise(&self, _prompt: &str) -> Result<String, String> {
        let _ = self.spent.lock().expect("lock").send(AdvisedRun {
            model: "glm-5.4".into(),
            provider: "zai".into(),
            usage: Usage::new(14_000, ADVISOR_OUTPUT, 0, 0),
        });
        Ok(ADVICE.into())
    }
}

#[async_trait]
impl Provider for Recording {
    fn model(&self) -> &str {
        "mock"
    }

    async fn turn(
        &self,
        req: TurnRequest,
    ) -> Result<BoxStream<'static, StreamEvent>, ProviderError> {
        let text: Vec<String> = req
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                TurnBlock::Text(text) => Some(text.clone()),
                TurnBlock::ToolResult(result) => Some(result.content.clone()),
                TurnBlock::Thinking(_) | TurnBlock::ToolUse(_) => None,
            })
            .collect();
        self.requests.lock().expect("lock").push(text.join("\n"));
        self.inner.turn(req).await
    }

    async fn count_tokens(&self, _req: &TurnRequest) -> Result<u32, ProviderError> {
        Ok(0)
    }
}

// ========================================================================
// Functions
// ========================================================================

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// What a test's engine was built with, for the assertions to read.
struct Session {
    engine: Engine,
    requests: Arc<Mutex<Vec<String>>>,
    sink: CapturingSink,
}

/// An engine over `turns`, with an advisor when `advisor` is set, and a
/// context manager that keeps only one recent entry so a compaction drops the
/// consult.
fn session(turns: Vec<ScriptedTurn>, advisor: bool) -> Session {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let cwd = std::env::temp_dir().join(format!("summer-advise-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&cwd).expect("a temp root");
    std::fs::write(cwd.join("lex.rs"), "pub fn lex(input: &str) {}\n").expect("a source file");

    let (spent, advised) = channel();
    let mut builtin = Builtin::new();
    if advisor {
        builtin = builtin.with_advisor(Arc::new(FakeAdvisor {
            spent: Mutex::new(spent),
        }));
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let sink = CapturingSink::default();
    let (_decisions, permissions) = channel();
    let engine = EngineBuilder::new(
        cwd.clone(),
        "system".into(),
        Box::new(Recording {
            inner: MockProvider::new(turns),
            requests: requests.clone(),
        }),
        Dispatcher::new(builtin.tools()).expect("built-in names are unique"),
        Arc::new(Broker::permissive(cwd)),
        Box::new(sink.clone()),
        permissions,
    )
    .limits(Limits::defaults())
    .context(ContextManager::new(180_000, 1))
    .advised(advised)
    .build()
    .expect("an engine records its start");
    Session {
        engine,
        requests,
        sink,
    }
}

/// A turn asking for one call to `name` with `args`.
fn call_turn(id: &str, name: &str, args: &str) -> ScriptedTurn {
    ScriptedTurn {
        events: vec![
            StreamEvent::ToolCallStart(ToolCallStart {
                call: CallId::new(id.into()),
                name: name.into(),
            }),
            StreamEvent::ToolCallDelta(args.into()),
            StreamEvent::BlockEnd,
            StreamEvent::TurnEnd(TurnEnd {
                stop: StopReason::ToolUse,
                usage: Usage::new(10, 5, 0, 0),
            }),
        ],
    }
}

fn finish_turn() -> ScriptedTurn {
    ScriptedTurn {
        events: vec![
            StreamEvent::TextDelta("done".into()),
            StreamEvent::BlockEnd,
            StreamEvent::TurnEnd(TurnEnd {
                stop: StopReason::EndTurn,
                usage: Usage::new(3, 2, 0, 0),
            }),
        ],
    }
}

/// The turns of a session that read a file, then consulted.
fn read_then_advise() -> Vec<ScriptedTurn> {
    vec![
        call_turn("toolu_read", "read", r#"{"path":"lex.rs"}"#),
        call_turn(
            "toolu_advise",
            "advise",
            r#"{"question":"one pass or two?"}"#,
        ),
        finish_turn(),
    ]
}

/// `rounds` turns that each read a file that does not exist, then a finish.
fn failing_rounds(rounds: usize) -> Vec<ScriptedTurn> {
    (0..rounds)
        .map(|round| {
            call_turn(
                &format!("toolu_{round}"),
                "read",
                r#"{"path":"missing.rs"}"#,
            )
        })
        .chain(std::iter::once(finish_turn()))
        .collect()
}

// ========================================================================
// Tests
// ========================================================================

#[tokio::test]
async fn an_advise_call_is_journaled_with_the_brief_the_harness_wrote() {
    // The journal has to show what the advisor read, or an advice that sent
    // the session wrong cannot be traced to the brief that caused it.
    let mut session = session(read_then_advise(), true);
    session.engine.turn(TASK.into()).await.unwrap();

    let args = session
        .sink
        .records()
        .into_iter()
        .find_map(|record| match record.kind {
            RecordKind::ToolCall(call) if call.name == "advise" => Some(call.args),
            _ => None,
        })
        .expect("the advise call was journaled");
    let brief = args["brief"].as_str().expect("the harness wrote a brief");
    assert!(brief.contains(TASK), "{brief}");
    assert!(
        brief.contains("lex.rs"),
        "the read is in what was tried: {brief}"
    );
    assert_eq!(args["files"], serde_json::json!(["lex.rs"]));
    assert_eq!(
        args["question"], "one pass or two?",
        "the model's own words survive"
    );
}

#[tokio::test]
async fn the_advisors_spend_is_journaled_apart_and_counted() {
    // Apart, so a reader can price it at the advisor's rates; counted, so the
    // runaway guard cannot be walked through by consulting.
    let mut session = session(read_then_advise(), true);
    session.engine.turn(TASK.into()).await.unwrap();

    let advised: Vec<journal::Advised> = session
        .sink
        .records()
        .into_iter()
        .filter_map(|record| match record.kind {
            RecordKind::Advised(advised) => Some(advised),
            _ => None,
        })
        .collect();
    assert_eq!(advised.len(), 1);
    assert_eq!(advised[0].call, CallId::new("toolu_advise".into()));
    assert_eq!(
        (advised[0].provider.as_str(), advised[0].model.as_str()),
        ("zai", "glm-5.4")
    );
    assert_eq!(
        session.engine.spent().output,
        5 + 5 + 2 + ADVISOR_OUTPUT,
        "three executor rounds plus the consult"
    );
}

#[tokio::test]
async fn the_advice_outlives_a_compaction_that_drops_the_consult() {
    // Pinned means the next request still carries it after the `advise`
    // result itself has left the window; without that the model drifts back
    // to its first idea a compaction later.
    let mut turns = read_then_advise();
    turns.push(finish_turn());
    let mut session = session(turns, true);
    session.engine.turn(TASK.into()).await.unwrap();

    let dropped = session.engine.compact_now().await.unwrap();
    assert!(dropped > 0, "the consult is in the droppable range");
    session.engine.turn("carry on".into()).await.unwrap();

    let last = session
        .requests
        .lock()
        .expect("lock")
        .last()
        .cloned()
        .expect("a request");
    assert!(last.contains("<pinned_advice>"), "{last}");
    assert!(last.contains(ADVICE), "{last}");
}

#[tokio::test]
async fn a_model_failing_round_after_round_is_told_to_consult_at_most_twice() {
    // Three times the stuck threshold of failures in one turn: the nudge fires
    // on the sixth and the twelfth, and not on the eighteenth, because a model
    // that ignored two will ignore a third and each costs window.
    let mut session = session(failing_rounds(18), true);
    session.engine.turn(TASK.into()).await.unwrap();

    let records = session.sink.records();
    let nudges = session
        .sink
        .user_messages()
        .into_iter()
        .filter(|text| text.contains(NUDGE_MARK))
        .count();
    assert_eq!(nudges, 2);
    let first = records
        .iter()
        .position(|record| {
            matches!(&record.kind, RecordKind::UserMessage { text } if text.contains(NUDGE_MARK))
        })
        .expect("a nudge");
    let failures_before = records[..first]
        .iter()
        .filter(|record| matches!(record.kind, RecordKind::ToolResult(_)))
        .count();
    assert_eq!(failures_before, 6, "the nudge waits for six failed rounds");
}

#[tokio::test]
async fn a_model_with_no_advisor_is_never_told_to_consult() {
    // Telling it to call a tool it was not given is a failed call of its own.
    let mut session = session(failing_rounds(7), false);
    session.engine.turn(TASK.into()).await.unwrap();

    assert!(
        session
            .sink
            .user_messages()
            .iter()
            .all(|text| !text.contains(NUDGE_MARK))
    );
}
