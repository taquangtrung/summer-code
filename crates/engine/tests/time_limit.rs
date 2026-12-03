//! Per-turn wall-clock limit: the half-time and 80% notes, each sent at most
//! once per turn, and stopping with [`LimitKind::Time`] before starting a new
//! model round once the limit has passed.

// Test-fixture fs (staging a temp root), not agent-driven work.
#![allow(clippy::disallowed_methods)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use journal::{CallId, JournalSink, Record, RecordKind, StopReason, Usage};
use provider::{
    MockProvider, Provider, ProviderError, ScriptedTurn, StreamEvent, ToolCallStart, TurnBlock,
    TurnEnd, TurnRequest,
};
use sandbox::Broker;
use summer_engine::{Engine, EngineBuilder, LimitKind, Limits, Stop};
use tools::{Builtin, Dispatcher, ToolSource};

// ========================================================================
// Data Structures
// ========================================================================

#[derive(Clone, Default)]
struct CapturingSink {
    records: Arc<Mutex<Vec<Record>>>,
}

/// A [`MockProvider`] that advances a shared clock on each model round and
/// records the text of every request sent to the model.
struct SteppingProvider {
    inner: MockProvider,
    now: Arc<Mutex<Instant>>,
    requests: Arc<Mutex<Vec<String>>>,
    steps: Mutex<VecDeque<Duration>>,
}

struct Session {
    engine: Engine,
    requests: Arc<Mutex<Vec<String>>>,
    sink: CapturingSink,
}

// ========================================================================
// Implementations
// ========================================================================

impl CapturingSink {
    fn records(&self) -> Vec<Record> {
        self.records.lock().expect("sink lock").clone()
    }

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
impl Provider for SteppingProvider {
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
        if let Some(step) = self.steps.lock().expect("lock").pop_front() {
            let mut now = self.now.lock().expect("lock");
            *now += step;
        }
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

fn session(time_limit: Duration, turns: Vec<ScriptedTurn>, steps: Vec<Duration>) -> Session {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let cwd = std::env::temp_dir().join(format!("summer-time-limit-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&cwd).expect("a temp root");
    std::fs::write(cwd.join("note.txt"), "hello\n").expect("a fixture file");

    let now = Arc::new(Mutex::new(Instant::now()));
    let clock_now = now.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let sink = CapturingSink::default();
    let (_decisions, permissions) = channel();
    let engine = EngineBuilder::new(
        cwd.clone(),
        "system".into(),
        Box::new(SteppingProvider {
            inner: MockProvider::new(turns),
            now,
            requests: requests.clone(),
            steps: Mutex::new(steps.into()),
        }),
        Dispatcher::new(Builtin::new().tools()).expect("built-in names are unique"),
        Arc::new(Broker::permissive(cwd)),
        Box::new(sink.clone()),
        permissions,
    )
    .limits(Limits {
        time_limit: Some(time_limit),
        ..Limits::defaults()
    })
    .clock(move || *clock_now.lock().expect("clock lock"))
    .build()
    .expect("an engine records its start");

    Session {
        engine,
        requests,
        sink,
    }
}

fn read_turn(index: usize) -> ScriptedTurn {
    ScriptedTurn {
        events: vec![
            StreamEvent::ToolCallStart(ToolCallStart {
                call: CallId::new(format!("toolu_read_{index}")),
                name: "read".into(),
            }),
            StreamEvent::ToolCallDelta(r#"{"path":"note.txt"}"#.into()),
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

// ========================================================================
// Tests
// ========================================================================

#[tokio::test]
async fn time_notes_fire_once_at_half_and_eighty_percent_then_limit_stops_turn() {
    // 10-minute budget, stepping across 40%, 50%, 70%, 80%, 90%, and 100%.
    // Round 7 is scripted as a canary and must never run once the limit hits.
    let limit = Duration::from_secs(600);
    let turns = vec![
        read_turn(1),
        read_turn(2),
        read_turn(3),
        read_turn(4),
        read_turn(5),
        read_turn(6),
        finish_turn(),
    ];
    let steps = vec![
        Duration::from_secs(240), // round 1 ends at 4m (40%): no note
        Duration::from_secs(60),  // round 2 ends at 5m (50%): half note (5 minutes left)
        Duration::from_secs(120), // round 3 ends at 7m (70%): no duplicate half note
        Duration::from_secs(60),  // round 4 ends at 8m (80%): 80% note (2 minutes left)
        Duration::from_secs(60),  // round 5 ends at 9m (90%): no duplicate 80% note
        Duration::from_secs(60),  // round 6 ends at 10m (100%): turn stops before round 7
    ];
    let mut session = session(limit, turns, steps);

    let summary = session.engine.turn("solve the task".into()).await.unwrap();
    assert_eq!(summary.stop, Stop::HitLimit(LimitKind::Time));

    let requests = session.requests.lock().expect("lock").clone();
    assert_eq!(requests.len(), 6, "round 7 must not start once time is up");
    assert!(!requests[0].contains("Time check:"));
    assert!(!requests[1].contains("Time check:"), "nothing before half");
    assert!(
        requests[2].contains(
            "Time check: 5 minutes of this task's 10 minutes are left. Prioritize having \
             a working version of what the task asks for in place over further exploration."
        ),
        "{}",
        requests[2]
    );
    assert!(
        !requests[3].contains("Time check: only"),
        "80% note must not fire before 80%"
    );
    assert!(
        requests[4].contains(
            "Time check: only 2 minutes of 10 minutes are left. Stop exploring. Make sure \
             what the task asks for exists and works now, verify it once, and finish. \
             Work still in progress when time runs out is lost."
        ),
        "{}",
        requests[4]
    );

    let notes: Vec<String> = session
        .sink
        .user_messages()
        .into_iter()
        .filter(|text| text.starts_with("Time check:"))
        .collect();
    assert_eq!(notes.len(), 2, "each note is sent at most once: {notes:?}");
    assert!(notes[0].starts_with("Time check: 5 minutes of this task's 10 minutes"));
    assert!(notes[1].starts_with("Time check: only 2 minutes of 10 minutes"));
}

#[tokio::test]
async fn sub_minute_durations_are_formatted_in_seconds() {
    let limit = Duration::from_secs(40);
    let turns = vec![read_turn(1), read_turn(2), read_turn(3), finish_turn()];
    let steps = vec![
        Duration::from_secs(20), // 50%: 20 seconds of 40 seconds left
        Duration::from_secs(12), // 80%: 8 seconds of 40 seconds left
        Duration::from_secs(8),  // 100%: stop before round 4
    ];
    let mut session = session(limit, turns, steps);

    let summary = session.engine.turn("quick task".into()).await.unwrap();
    assert_eq!(summary.stop, Stop::HitLimit(LimitKind::Time));

    let notes: Vec<String> = session
        .sink
        .user_messages()
        .into_iter()
        .filter(|text| text.starts_with("Time check:"))
        .collect();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes[0].contains("20 seconds of this task's 40 seconds"),
        "{}",
        notes[0]
    );
    assert!(
        notes[1].contains("only 8 seconds of 40 seconds"),
        "{}",
        notes[1]
    );
}
