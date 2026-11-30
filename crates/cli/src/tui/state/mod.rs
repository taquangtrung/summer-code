//! The view model: a pure reducer over the [`UiEvent`] stream.
//!
//! The terminal is untestable; the logic in front of it must not be. This module
//! is that logic. [`reduce`] folds one [`UiEvent`] into a [`TuiState`], and
//! everything the UI shows is that fold — exactly as session state is a fold of
//! the journal. The driver never interprets an event; it hands it here.

use std::collections::HashMap;

use std::time::{Duration, Instant};

use engine::{Stop, UiEvent};
use journal::{CallId, Outcome, Usage};
use provider::{CopilotModel, Effort, ProviderId, ProviderProfile};
use tools::{COMMAND_TOOLS, failed_exit_code, is_annotation_line, reports_failed_exit};

use crate::mode::ExecutionMode;
use crate::tui::shell::strip_shell_context;
use crate::tui::statusline::Statusline;
use crate::tui::view::EDIT_TOOL;

// ========================================================================
// Constants
// ========================================================================

/// Lines past which a notice opens folded to its first line. `/help` and the
/// usage dashboard run to dozens of rows that would push the conversation off
/// screen; a one-line command result shows whole.
const NOTICE_FOLD_LINES: usize = 6;

/// How long the auto-mode acceptance note stays above the prompt, counted from
/// the newest acceptance. Deliberately short, and *not* paused while a turn
/// runs: acceptances arrive continuously through
/// an auto-mode turn, so a longer stay would only trade the banner's stack of
/// `Auto-accepted:` lines for a permanent one. The note's whole job is to
/// explain the permission prompt that did not appear; the transcript already
/// shows the call itself.
const AUTO_ACCEPT_TIMEOUT: Duration = Duration::from_secs(2);

const SECS_PER_MINUTE: u64 = 60;
const SECS_PER_HOUR: u64 = 3600;
const SECS_PER_DAY: u64 = 86400;
const SECS_PER_WEEK: u64 = 86400 * 7;
const SECS_PER_MONTH: u64 = 86400 * 30;
const SECS_PER_YEAR: u64 = 86400 * 365;

/// The tool whose arguments are the agent's plan.
const PLAN_TOOL: &str = "plan";

/// The most characters a tool row's argument summary keeps.
const ARGS_SUMMARY_LIMIT: usize = 60;

/// What `grep` searches when its call names no path: the whole tree, which is
/// what `rg` is handed in that case.
const GREP_DEFAULT_PATH: &str = ".";

// ========================================================================
// Data Structures
// ========================================================================

/// The session's view state. Everything the UI shows is derived from this, and
/// this is a fold of the [`UiEvent`] stream.
pub struct TuiState {
    /// User turns, assistant text, thinking, tool views, and errors, in order.
    /// The driver renders the whole transcript each redraw; the view tail-scrolls
    /// so the newest content stays in view.
    pub transcript: Vec<Item>,
    /// Messages submitted while a turn ran, oldest first, sent one per turn as
    /// each finishes. Shown above the input so a queued message is visibly
    /// waiting rather than looking dropped.
    pub queued: Vec<String>,
    /// The agent's latest plan, from its last `plan` call, drawn as a checklist
    /// under the progress line while a turn runs. `None` until it writes one.
    pub plan: Option<PlanDisplay>,
    /// What `!` commands printed since the last message, waiting to go to the
    /// agent with the next one.
    pub shell_context: Vec<String>,
    /// The prompt size at which the engine compacts history, for the warning
    /// that it is getting close. Read from the engine at startup and after
    /// every model switch, since the budget follows the model.
    pub context_budget: Option<u64>,
    /// When each turn began, oldest first. `/rewind n` restores the workspace to
    /// the nth-from-last entry; nothing else reads it.
    pub turn_starts: Vec<std::time::SystemTime>,
    /// A turn is in flight. Drives the spinner and whether the prompt is active.
    pub streaming: bool,
    /// When the in-flight turn started, to render its elapsed-time progress
    /// line at the tail of the conversation area. `Some` only while streaming;
    /// cleared when the turn ends or fails.
    pub turn_started_at: Option<Instant>,
    /// What the in-flight turn spent over all its rounds, once its `Usage`
    /// event arrives. The end-of-turn line reads it; `None` until then.
    pub turn_tokens: Option<Usage>,
    /// When the thinking block at the tail of the transcript began, so it can
    /// say how long it took once the model moves on. `None` outside one.
    pub thinking_started_at: Option<Instant>,
    /// Estimated or reported tokens uploaded (input + cache) for the current turn.
    pub turn_uploaded_tokens: u64,
    /// Estimated or reported tokens downloaded/generated for the current turn.
    pub turn_downloaded_tokens: u64,
    /// Characters streamed for the current turn so far, for real-time token estimation.
    pub streaming_output_chars: usize,
    /// The current execution mode (Auto, Interactive, Plan).
    pub execution_mode: ExecutionMode,
    /// The status line: model, spend, backend, cwd.
    pub status: Status,
    /// Per-turn usage, in arrival order. `/usage` summarizes it.
    pub usage: Vec<Usage>,
    /// What delegated sub-sessions spent, in arrival order.
    ///
    /// Kept apart from [`usage`](Self::usage) rather than appended to it: that
    /// vector's length is the session's turn count, and folding a subagent's
    /// bill into it would report delegations as turns this session took.
    pub delegated: Vec<Usage>,
    /// Session metadata captured once at startup, for `/status` and `/policy`.
    pub session_id: String,
    /// The title the engine generated for this session, once it has (see
    /// `session::learn_session_title`).
    pub session_title: Option<String>,
    /// Where this workspace's session journals live (the bootstrap-chosen
    /// store), so `/sessions`, `/resume`, and `/status` never reconstruct —
    /// and so never disagree with — the path the journal was opened at.
    pub sessions_dir: String,
    pub provider: String,
    /// The current provider's id, alongside the label above. `/effort`'s save
    /// path needs the id (not the human label) to persist, and this is the one
    /// place it lives for the running session.
    pub provider_id: ProviderId,
    pub policy: String,
    /// The statusline template, rendered against `status` each redraw. Built
    /// once from the `[tui] statusline` config at startup.
    pub statusline: Statusline,
    /// A permission prompt the broker is waiting on, rendered inline until
    /// answered. `None` outside a prompt. Set by the driver (not `reduce`, since
    /// a prompt is not a `UiEvent`); the view renders it in place of the prompt.
    pub pending_prompt: Option<PromptDisplay>,
    /// A `/model` selection in progress, rendered inline until answered or
    /// cancelled. `None` outside a picker. Set by the driver, the same way
    /// `pending_prompt` is: picking a provider or model is not a `UiEvent`
    /// either.
    pub pending_picker: Option<PickerDisplay>,
    /// Errors held in a banner above the prompt ([`TuiState::notify_error`]).
    /// Only Esc or `/clear` dismisses them: an error raised mid-turn would
    /// scroll out of sight in the transcript before it was read, and it is the
    /// one message that must not. Every other system message is an
    /// [`Item::Notice`] in the transcript instead.
    pub pending_messages: Vec<Notice>,
    /// The most recent command auto mode answered for, shown as one transient
    /// line above the prompt ([`Self::auto_accepted_line`]). The newest
    /// acceptance replaces the older one rather than stacking under it, and
    /// the note leaves [`AUTO_ACCEPT_TIMEOUT`] after it -- unlike the banner,
    /// which accumulates and holds through a turn. Set by the driver
    /// (`run_turn`'s auto arm), the same way `pending_prompt` is.
    pub auto_accepted: Option<AutoAccepted>,
    /// A device-flow login is waiting on the user or on GitHub, with this
    /// status text. `None` outside a login. Its own key-reading loop owns
    /// every keystroke while this is set (the same way a turn's does), so the
    /// view must not render the normal editable prompt underneath it -- that
    /// would look typeable while every key actually went to the login
    /// instead.
    pub pending_login: Option<String>,
    /// An API-key entry (`/login <provider>` with no token) in progress,
    /// rendered as a masked box in place of the prompt. `None` outside
    /// entry. Set by the driver the same way `pending_picker` is: typing a
    /// key is not a `UiEvent`.
    pub pending_secret: Option<SecretInput>,
    /// How many monitor violations have already been put in the transcript, so
    /// each is reported once rather than re-listed after every turn.
    pub reported_violations: usize,
    /// How many rows the transcript is scrolled back from its newest line.
    ///
    /// `0` is follow-the-tail, which is what a streaming turn wants. Anything
    /// higher pins the view, so the user can read what scrolled past without the
    /// next delta yanking them back down (see [`TuiState::scroll_anchor`]).
    /// Clamped against the real content height each redraw, in the view,
    /// because that is what knows the wrapped line count and the viewport.
    pub scroll_up: usize,
    /// While scrolled back: the width the transcript was last wrapped at and
    /// the rows it came to. The view grows `scroll_up` by whatever arrived
    /// since, which is what keeps a pinned view on the line being read;
    /// counted from the bottom alone, every streamed row pushed it up one.
    /// `None` at the tail, where nothing needs counting.
    pub scroll_anchor: Option<(u16, usize)>,
    /// Which transcript item each on-screen transcript row belongs to, as of
    /// the last frame, so a click can fold or unfold the section under it.
    /// Written by the view, which is what knows the wrapping and the scroll.
    pub fold_rows: FoldRows,
    /// The transcript section the keyboard has selected to fold or unfold,
    /// by index; `None` while keys go to the prompt. Checked against the
    /// transcript on every use, since a rewind or `/clear` can take the item
    /// away underneath it.
    pub selected_section: Option<usize>,
    /// The selection moved or its section changed size since the last frame,
    /// so the view should scroll it into sight.
    pub reveal_section: bool,
    /// Whether new tool calls render with their body expanded, toggled by
    /// `/tools`.
    ///
    /// The flag lives on the state, not only on each [`ToolView`], so the
    /// preference applies to calls that have not happened yet. A toggle that
    /// only flipped the items already on screen would silently revert on the
    /// next tool call, which is the shape `/thinking` has and is the reason it
    /// reads as not working.
    pub expand_tools: bool,
    /// The Ctrl+O detail pager, for vim-motion navigation of the whole
    /// transcript. `None` in the normal chat layout; `Some` overlays a
    /// full-screen pager that owns every key (j/k, Ctrl-D/U, Ctrl-F/B, gg/G,
    /// ...) until toggled off. Independent of `scroll_up` so browsing it does
    /// not fight a streaming turn's follow-the-tail.
    pub detail: Option<Detail>,
    /// Per-model reasoning effort (`/effort`), remembered for the session.
    /// Absent means off (the default): some models 400 on `output_config.effort`,
    /// so effort is opt-in. A `/effort` call applies the new level live; switching
    /// models restores each one's setting. Runtime only, like the model choice
    /// itself -- the config file is read-only, so it does not persist across
    /// restarts.
    pub efforts: HashMap<String, Effort>,
    /// Models fetched live from Copilot's `/models`, cached for the session so
    /// reopening `/model` does not re-query the network unless re-authenticated.
    pub cached_copilot_models: Option<Vec<CopilotModel>>,
}

/// The detail pager's state: a scroll offset into the wrapped transcript and a
/// half-typed `gg` prefix. The offset is in wrapped rows from the top, clamped
/// against the content height each redraw -- the view is the one place that
/// knows the wrapped line count and the viewport, the same reason
/// [`TuiState::scroll_up`] is clamped there too.
/// The transcript rows of the last frame, top to bottom from screen row
/// `top`: the index of the foldable item each row draws, or `None` for a row
/// that is not part of one (a reply, a spacer, or an overlay above it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoldRows {
    pub top: u16,
    pub owners: Vec<Option<usize>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Detail {
    /// Wrapped rows from the top of the transcript.
    pub offset: usize,
    /// The first `g` of a `gg` has been typed and is waiting for the second.
    pub pending_g: bool,
}

/// One held error in the banner above the prompt: its text and when it was
/// posted, so the banner can say how long it has waited. Only
/// [`TuiState::notify_error`] posts one.
#[derive(Debug, Clone)]
pub struct Notice {
    pub text: String,
    pub at: Instant,
}

/// The most recent command auto mode answered for, and when: what the
/// transient acceptance line above the prompt shows, and the clock
/// [`AUTO_ACCEPT_TIMEOUT`] counts down from. A driver-set note rather than a
/// `UiEvent` fold, the same way `pending_prompt` is: answering a broker
/// prompt is not something the engine narrates.
#[derive(Debug, Clone)]
pub struct AutoAccepted {
    /// What the broker asked to do, verbatim (the permission prompt's
    /// description).
    pub description: String,
    /// When the acceptance happened.
    pub at: Instant,
}

/// A masked API-key entry (`/login <provider>` with no token): which provider
/// the key is for, and the buffer being typed. The view renders one `*` per
/// character ([`SecretInput::masked`]) in place of the normal prompt, and the
/// driver routes every key to it while it is open -- the same interception
/// pattern a picker or permission prompt uses -- so the key never sits in the
/// clear-text command buffer (or its recallable history). Append-and-backspace
/// only, like every password field: no cursor motion, so the cursor is always
/// at the end and needs no separate offset.
#[derive(Debug)]
pub struct SecretInput {
    /// The provider whose key is being typed: the entry box's label, and the
    /// id the key is stored under on confirm.
    pub id: ProviderId,
    buffer: String,
}

impl SecretInput {
    pub fn new(id: ProviderId) -> Self {
        Self {
            id,
            buffer: String::new(),
        }
    }

    /// The typed key. Only the store path reads it; the view renders
    /// [`Self::masked`] instead.
    pub fn secret(&self) -> &str {
        &self.buffer
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// Append one typed character.
    pub fn push(&mut self, ch: char) {
        self.buffer.push(ch);
    }

    /// Delete the last character; whether anything was deleted.
    pub fn pop(&mut self) -> bool {
        self.buffer.pop().is_some()
    }

    /// Append pasted text. The surrounding whitespace a clipboard often
    /// carries (a copied key picked up a trailing newline) is trimmed rather
    /// than stored: no provider's key legitimately starts or ends in
    /// whitespace, and a pasted `\n` would otherwise join the buffer a Backspace
    /// has to find. Interior characters are kept as-is -- faithfulness to the
    /// clipboard beats guessing at an internal typo.
    pub fn push_str(&mut self, text: &str) {
        for ch in text.trim().chars() {
            self.buffer.push(ch);
        }
    }

    /// The display form: one `*` per typed character, so the length is
    /// visible while the key itself never is.
    pub fn masked(&self) -> String {
        "*".repeat(self.buffer.chars().count())
    }
}

/// One row of the transcript.
#[derive(Debug)]
pub enum Item {
    /// A user prompt, as submitted.
    User(String),
    /// Assistant text, growing on `TextDelta`.
    Assistant(String),
    /// A thinking block. Collapsed by default: it is provenance, not the answer.
    /// `duration` is how long the model thought, set once the block ends;
    /// `None` while it is still growing, and for a block rebuilt from a
    /// journal, which records no timing.
    Thinking {
        text: String,
        collapsed: bool,
        duration: Option<Duration>,
    },
    /// One tool call's view, from `ToolStarted` to `ToolFinished`.
    Tool(ToolView),
    /// A turn-level failure (a `Failed` event), rendered inline.
    Error(String),
    /// A system message: a command's result or a login-flow update, from
    /// [`TuiState::notify`]. A long one opens folded to its first line.
    Notice { text: String, collapsed: bool },
    /// What a finished turn took, closing it in the transcript.
    TurnSummary(TurnSummary),
}

impl Item {
    /// Whether this kind of item folds: thinking, a tool call, a notice.
    pub fn folds(&self) -> bool {
        matches!(
            self,
            Self::Notice { .. } | Self::Thinking { .. } | Self::Tool(_)
        )
    }

    /// Fold an unfolded section or unfold a folded one, reporting whether this
    /// kind of item folds at all.
    pub fn toggle_fold(&mut self) -> bool {
        match self {
            Self::Notice { collapsed, .. } | Self::Thinking { collapsed, .. } => {
                *collapsed = !*collapsed;
            }
            Self::Tool(view) => view.collapsed = !view.collapsed,
            Self::Assistant(_) | Self::Error(_) | Self::TurnSummary(_) | Self::User(_) => {}
        }
        self.folds()
    }
}

/// The one dim line that ends a turn: how long it ran, what it cost, and the
/// counts a developer checks first (did it change files, did anything fail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSummary {
    /// Tokens the turn's rounds wrote, thinking included.
    pub downloaded: u64,
    /// Edits that landed this turn.
    pub edits: usize,
    pub elapsed: Duration,
    /// Commands that exited non-zero, were killed, or timed out this turn.
    pub failed_commands: usize,
    /// The turn ended as `Done`, rather than cancelled or stopped short.
    pub finished: bool,
    /// Tokens the turn's rounds sent, cached or not, across all of them.
    pub uploaded: u64,
}

/// The view of one tool call across its lifecycle.
#[derive(Debug)]
pub struct ToolView {
    pub call: CallId,
    pub name: String,
    /// A short, human-readable summary of the arguments (the path, the command).
    pub args_summary: String,
    pub status: ToolStatus,
    /// The outcome's content or message, once the call finished.
    pub body: Option<String>,
    pub collapsed: bool,
    /// What the finished call came to, in a few words (`1 match`, `40 lines`,
    /// `exit 1`), so the row answers it without being expanded. Worked out
    /// once when the call finishes rather than on every redraw, since that
    /// means counting the lines of a body that can be a whole file.
    pub result_note: Option<String>,
}

/// Where a tool call is in its lifecycle. Mirrors [`Outcome`] with a `Running`
/// state for the in-flight phase.
///
/// `Pending` is part of the lifecycle the T2 prompt introduces (a tool the
/// broker is about to authorize, before it runs); the engine narrates a tool as
/// `Running` from its first event, so `Pending` is not constructed until then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    #[allow(dead_code)]
    Pending,
    Running,
    Done,
    Denied,
    Failed,
    TimedOut,
}

/// A plan as the checklist shows it: its steps, which one is active, and
/// whether the whole thing finished or stalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDisplay {
    /// The 1-based active step, as the `plan` tool takes it; `None` when the
    /// model named none.
    pub active: Option<usize>,
    pub progress: PlanProgress,
    pub steps: Vec<String>,
}

/// Where a plan stands, from the `plan` tool's `status` argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanProgress {
    Blocked,
    Completed,
    /// The schema's default, and what an unrecognized status reads as.
    InProgress,
}

/// The status line contents. Plain strings and numbers: the view model owns no
/// engine types, so it stays testable and serialization-free.
#[derive(Debug, Clone)]
pub struct Status {
    pub model: String,
    /// The current model's reasoning effort, rendered form (e.g. `"xhigh"`).
    /// `None` is off (the default). A cached mirror of `efforts[model]` so the
    /// statusline can show it without reaching into the per-model map.
    pub effort: Option<String>,
    /// The session's execution mode (Auto, Interactive, Plan).
    pub execution_mode: ExecutionMode,
    /// Cumulative billed tokens this session (`input + output + cache_write`),
    /// the runaway budget. Distinct from `context_tokens`.
    pub total_tokens: u64,
    /// Tokens occupying the context window right now: the last round's
    /// `input + cache_read + cache_write + output`. `total_tokens` excludes
    /// `cache_read` (the runaway guard does not bill cache hits), so this is a
    /// separate number -- the window counts cached tokens because they still
    /// occupy it.
    pub context_tokens: u64,
    /// The current model's context-window capacity, resolved at model selection
    /// from Copilot's live `/models` when available (the static registry
    /// otherwise). `None` only for a model neither source knows. Drives the
    /// `{ctx}` percentage; the statusline falls back to the registry too.
    pub context_window: Option<u64>,
    pub cwd: String,
}

/// A permission prompt awaiting an answer, for the view to render inline.
#[derive(Debug, Clone)]
pub struct PromptDisplay {
    /// When the prompt starts taking answers. Keys before this are swallowed:
    /// they were typed toward the message being composed, not at a question
    /// that had not been drawn yet.
    pub armed_at: Instant,
    pub description: String,
    /// What the write would change, drawn under the question. See
    /// [`PromptRequest::diff`](crate::tui::prompt::PromptRequest::diff).
    pub diff: Option<String>,
    pub offer: Option<String>,
    pub selected: usize,
}

/// An open `/model` picker: which stage it is showing, and the highlighted
/// row. Provider selection drills into that provider's models; a model
/// selection confirms it.
#[derive(Debug)]
pub struct PickerDisplay {
    pub selected: usize,
    pub stage: PickerStage,
}

/// Which level of the picker is showing.
#[derive(Debug)]
pub enum PickerStage {
    Models {
        profile: &'static ProviderProfile,
        /// Models fetched live from Copilot's `/models`; `None` falls back to
        /// the profile's static catalog. Only GitHub Copilot ever sets this:
        /// its real catalog is account-specific, so it is the one provider
        /// that has to be discovered online rather than listed in the
        /// registry.
        dynamic_models: Option<Vec<CopilotModel>>,
    },
    /// Choosing a reasoning effort for a just-selected model: only the levels
    /// that model supports are listed. Confirming one applies it; a model with
    /// no supported effort skips this stage entirely (none is sent, so it cannot
    /// 400 on `output_config.effort`).
    Effort {
        profile: &'static ProviderProfile,
        model: String,
        levels: Vec<String>,
    },
    Providers {
        profiles: Vec<&'static ProviderProfile>,
    },
    /// `/resume` with no id: this project's past sessions, newest first, each
    /// row previewed by its generated title or, absent one, its first user
    /// message. Confirming one resumes it.
    Sessions { rows: Vec<SessionRow> },
    /// Esc Esc: the messages that opened this session's turns, newest first.
    /// Confirming one rewinds the conversation to just before it and puts it
    /// back in the editor.
    Rewind { rows: Vec<String> },
}

/// One `/resume` picker row: the session id (what `/resume <id>` takes),
/// a relative age (e.g. "5m ago"), and a one-line preview of what the session was about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub age: String,
    pub id: String,
    pub preview: String,
}

// ========================================================================
// PickerDisplay Implementations
// ========================================================================

impl PickerDisplay {
    /// Indices of rows whose text matches `query` (case-insensitive substring
    /// on what the picker shows: a provider's label, a static model's name, or
    /// a Copilot model's display name and id). An empty query matches every
    /// row, so the unfiltered list is the starting state. Drives the visible
    /// row count, the selection's clamp, and confirmation's index lookup.
    pub fn matching(&self, query: &str) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        let matches =
            |haystack: &str| needle.is_empty() || haystack.to_lowercase().contains(&needle);
        match &self.stage {
            PickerStage::Providers { profiles } => (0..profiles.len())
                .filter(|&i| matches(profiles[i].label))
                .collect(),
            PickerStage::Models {
                profile,
                dynamic_models,
            } => match dynamic_models {
                Some(models) => (0..models.len())
                    .filter(|&i| matches(&format!("{} {}", models[i].display_name(), models[i].id)))
                    .collect(),
                None => (0..profile.models.len())
                    .filter(|&i| matches(profile.models[i].name))
                    .collect(),
            },
            PickerStage::Effort { levels, .. } => {
                (0..levels.len()).filter(|&i| matches(&levels[i])).collect()
            }
            PickerStage::Rewind { rows } => {
                (0..rows.len()).filter(|&i| matches(&rows[i])).collect()
            }
            PickerStage::Sessions { rows } => (0..rows.len())
                .filter(|&i| {
                    matches(&format!(
                        "{} {} {}",
                        rows[i].id, rows[i].age, rows[i].preview
                    ))
                })
                .collect(),
        }
    }
}

// ========================================================================
// PlanDisplay Implementations
// ========================================================================

impl PlanDisplay {
    /// The plan a `plan` call's arguments describe, or `None` when they name
    /// no steps (a malformed call the tool itself will refuse).
    pub fn from_args(args: &serde_json::Value) -> Option<Self> {
        let steps: Vec<String> = args
            .get("steps")?
            .as_array()?
            .iter()
            .filter_map(|step| step.as_str().map(str::to_string))
            .collect();
        if steps.is_empty() {
            return None;
        }
        let active = args
            .get("active_step")
            .and_then(serde_json::Value::as_u64)
            .and_then(|step| usize::try_from(step).ok());
        let progress = match args.get("status").and_then(serde_json::Value::as_str) {
            Some("completed") => PlanProgress::Completed,
            Some("blocked") => PlanProgress::Blocked,
            _ => PlanProgress::InProgress,
        };
        Some(Self {
            active,
            progress,
            steps,
        })
    }
}

// ========================================================================
// Functions
// ========================================================================

impl TuiState {
    /// Fold or unfold the section drawn on screen row `row`, as of the last
    /// frame; `false` when no foldable section is there.
    pub fn toggle_fold_at(&mut self, row: u16) -> bool {
        let owner = row
            .checked_sub(self.fold_rows.top)
            .and_then(|offset| self.fold_rows.owners.get(usize::from(offset)))
            .copied()
            .flatten();
        owner
            .and_then(|index| self.transcript.get_mut(index))
            .is_some_and(Item::toggle_fold)
    }

    /// The selected section's index, when it still names a foldable item.
    pub fn selected_section(&self) -> Option<usize> {
        self.selected_section
            .filter(|&index| self.transcript.get(index).is_some_and(Item::folds))
    }

    /// Move the selection `step` sections, negative for older. With nothing
    /// selected, a step back selects the newest section; a step forward past
    /// the newest gives the keys back to the prompt, and a step back from the
    /// oldest stays on it.
    pub fn move_section_selection(&mut self, step: isize) {
        let sections: Vec<usize> = (0..self.transcript.len())
            .filter(|&index| self.transcript[index].folds())
            .collect();
        let current = self
            .selected_section()
            .and_then(|index| sections.iter().position(|&section| section == index));
        let next = match current {
            None if step < 0 => sections.len().checked_sub(1),
            None => None,
            Some(position) => {
                let target = position.saturating_add_signed(step);
                (step < 0 || target < sections.len()).then_some(target.min(sections.len() - 1))
            }
        };
        self.selected_section = next.map(|position| sections[position]);
        self.reveal_section = self.selected_section.is_some();
    }

    /// Fold the selected section if it is unfolded, or unfold it.
    pub fn toggle_selected_section(&mut self) {
        if let Some(index) = self.selected_section() {
            self.transcript[index].toggle_fold();
            self.reveal_section = true;
        }
    }

    pub fn new(status: Status) -> Self {
        let execution_mode = status.execution_mode;
        Self {
            turn_starts: Vec::new(),
            transcript: Vec::new(),
            queued: Vec::new(),
            plan: None,
            shell_context: Vec::new(),
            context_budget: None,
            streaming: false,
            turn_started_at: None,
            turn_tokens: None,
            thinking_started_at: None,
            turn_uploaded_tokens: 0,
            turn_downloaded_tokens: 0,
            streaming_output_chars: 0,
            execution_mode,
            status,
            usage: Vec::new(),
            delegated: Vec::new(),
            session_id: String::new(),
            session_title: None,
            sessions_dir: String::new(),
            provider: String::new(),
            provider_id: ProviderId::Anthropic,
            policy: String::new(),
            statusline: Statusline::default(),
            pending_prompt: None,
            pending_picker: None,
            pending_messages: Vec::new(),
            auto_accepted: None,
            pending_login: None,
            pending_secret: None,
            reported_violations: 0,
            scroll_up: 0,
            scroll_anchor: None,
            fold_rows: FoldRows::default(),
            selected_section: None,
            reveal_section: false,
            // Collapsed by default: a full transcript of tool output drowns the
            // conversation. `/tools` is what makes it reachable at all.
            expand_tools: false,
            detail: None,
            efforts: HashMap::new(),
            cached_copilot_models: None,
        }
    }

    /// Show `text` as a system message in the transcript, where the command
    /// that produced it was typed. A message identical to the notice right above
    /// it is not added again: four `!` commands in a row left four copies of the
    /// same advice, which read as four different messages.
    ///
    /// Posted mid-turn, it lands after the item streaming at that moment;
    /// [`stream_tail`] looks past it, so the stream keeps growing in place
    /// rather than splitting around the notice.
    pub fn notify(&mut self, text: impl Into<String>) {
        let text = capitalize_first(&text.into());
        if matches!(self.transcript.last(), Some(Item::Notice { text: last, .. }) if *last == text)
        {
            return;
        }
        let collapsed = text.lines().count() > NOTICE_FOLD_LINES;
        self.transcript.push(Item::Notice { text, collapsed });
    }

    /// Show an error in the banner above the prompt and **hold it**: only Esc
    /// in the driver, or `/clear`, dismisses it. "Could not store credential"
    /// is read twice, acted on, and only then allowed to leave. An identical
    /// error already held is replaced rather than stacked.
    pub fn notify_error(&mut self, text: impl Into<String>) {
        let text = capitalize_first(&text.into());
        self.pending_messages.retain(|notice| notice.text != text);
        self.pending_messages.push(Notice {
            text,
            at: Instant::now(),
        });
    }

    /// Whether the banner is currently held by an error: at least one notice
    /// posted through [`Self::notify_error`] is still showing. The driver
    /// routes an otherwise-unclaimed Esc to [`Self::clear_banner`] while this
    /// is true.
    pub fn banner_sticky(&self) -> bool {
        !self.pending_messages.is_empty()
    }

    /// Drop every held error: `/clear`, Esc on the banner, or a picker
    /// choice that settles what the error was about.
    pub fn clear_banner(&mut self) {
        self.pending_messages.clear();
    }

    /// Note a command auto mode just answered for. The newest note *replaces*
    /// any older one: acceptances arrive in bursts through an auto-mode turn,
    /// and the display is one transient line -- the accumulating banner is the
    /// shape this replaces.
    pub fn note_auto_accepted(&mut self, description: String) {
        self.auto_accepted = Some(AutoAccepted {
            description,
            at: Instant::now(),
        });
    }

    /// The acceptance note worth showing right now, or `None` once it has
    /// expired (or was never noted). Freshness is decided here, not in the
    /// view, so every redraw drops an expired note even if no expire wake has
    /// fired to clear the field yet.
    pub fn auto_accepted_line(&self) -> Option<&str> {
        let note = self.auto_accepted.as_ref()?;
        (note.at.elapsed() < AUTO_ACCEPT_TIMEOUT).then_some(note.description.as_str())
    }

    /// How long until the acceptance note leaves, for the driver's expire
    /// wake; `None` when there is nothing to expire. [`Duration::ZERO`] means
    /// the timeout already elapsed -- clear on the next tick. Unlike
    /// a held error, this runs *during* a turn: the note is a
    /// per-acceptance fact, not a banner the turn holds.
    pub fn auto_accepted_expiry(&self) -> Option<Duration> {
        let note = self.auto_accepted.as_ref()?;
        Some(AUTO_ACCEPT_TIMEOUT.saturating_sub(note.at.elapsed()))
    }

    /// Drop the acceptance note, however long it had left.
    pub fn clear_auto_accepted(&mut self) {
        self.auto_accepted = None;
    }
}

/// Rebuild the visible conversation from a session journal: user turns,
/// assistant text, thinking, and tool calls with their outcomes — the same
/// shapes [`reduce`] builds live, folded straight from the journal's records so
/// a resumed session opens on its own transcript instead of an empty screen.
/// Permission, usage, and bookkeeping records have no on-screen shape and are
/// skipped; tool calls render from the `ToolCall`/`ToolResult` pair (name,
/// args, outcome), so a `ToolUse` block inside a `ModelTurn` is not also
/// rendered (that would double every call).
pub fn rebuild_transcript(records: &[journal::Record]) -> Vec<Item> {
    let mut transcript = Vec::new();
    for record in records {
        match &record.kind {
            journal::RecordKind::UserMessage { text } => {
                transcript.push(Item::User(strip_shell_context(text).to_string()));
            }
            journal::RecordKind::ModelTurn(turn) => {
                for block in &turn.blocks {
                    match block {
                        journal::Block::Text { text } => {
                            transcript.push(Item::Assistant(text.clone()))
                        }
                        journal::Block::Thinking(thinking) => transcript.push(Item::Thinking {
                            text: thinking.text.clone(),
                            collapsed: true,
                            duration: None,
                        }),
                        // Rendered from the ToolCall/ToolResult events instead;
                        // see the doc comment.
                        journal::Block::ToolUse(_) => {}
                    }
                }
            }
            journal::RecordKind::ToolCall(call) => transcript.push(Item::Tool(ToolView {
                call: call.call.clone(),
                name: call.name.clone(),
                args_summary: summarize_args(&call.name, &call.args),
                status: ToolStatus::Running,
                body: None,
                collapsed: true,
                result_note: None,
            })),
            journal::RecordKind::ToolResult(result) => {
                // The newest still-open view for this call: a call id appearing
                // twice means the first never finished, and the open one is the
                // one this result closes.
                for item in transcript.iter_mut().rev() {
                    if let Item::Tool(view) = item
                        && view.call == result.call
                        && view.status == ToolStatus::Running
                    {
                        finish_tool(view, &result.outcome);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    // A turn cancelled mid-call leaves its tool view `Running`; close it as
    // timed-out-shaped bookkeeping so the rebuilt transcript never shows a
    // spinner for work that stopped when the session did.
    for item in &mut transcript {
        if let Item::Tool(view) = item
            && view.status == ToolStatus::Running
        {
            view.status = ToolStatus::TimedOut;
        }
    }
    transcript
}

/// Fold one [`UiEvent`] into the state. Pure and headless: this is where the
/// tests live.
///
/// `TextDelta` appends to the current assistant item (opening one if the last
/// item is not assistant text); `TurnReset` drops the in-flight assistant
/// message; `ToolStarted` pushes a running tool; `ToolFinished` sets its outcome;
/// `Usage` updates the status totals; `TurnEnded`/`Failed` end streaming.
pub fn reduce(state: &mut TuiState, event: UiEvent) {
    if !matches!(event, UiEvent::ThinkingDelta { .. }) {
        close_thinking(state);
    }
    match event {
        UiEvent::TurnStarted { user } => {
            state.turn_tokens = None;
            state.turn_uploaded_tokens = state
                .status
                .context_tokens
                .max((user.len() as u64).div_ceil(4));
            state.turn_downloaded_tokens = 0;
            state.streaming_output_chars = 0;
            state
                .transcript
                .push(Item::User(strip_shell_context(&user).to_string()));
            state.streaming = true;
            state.turn_started_at = Some(Instant::now());
        }
        UiEvent::TextDelta { text } => {
            state.streaming_output_chars += text.len();
            state.turn_downloaded_tokens = (state.streaming_output_chars as u64)
                .div_ceil(4)
                .max(state.turn_downloaded_tokens);
            match stream_tail(state) {
                Some(Item::Assistant(buf)) => buf.push_str(&text),
                _ => state.transcript.push(Item::Assistant(text)),
            }
        }
        UiEvent::ThinkingDelta { text } => {
            state.streaming_output_chars += text.len();
            state.turn_downloaded_tokens = (state.streaming_output_chars as u64)
                .div_ceil(4)
                .max(state.turn_downloaded_tokens);
            match stream_tail(state) {
                Some(Item::Thinking { text: buf, .. }) => buf.push_str(&text),
                _ => {
                    state.thinking_started_at = Some(Instant::now());
                    state.transcript.push(Item::Thinking {
                        text,
                        collapsed: true,
                        duration: None,
                    });
                }
            }
        }
        // The provider discarded the partial turn and re-sent it whole. The UI
        // has already been handed the dead attempt's deltas, so drop the in-flight
        // assistant message (text and thinking) back to the last non-streaming
        // item. This only ever touches the trailing stream of a
        // single round, which is where a restart can occur.
        UiEvent::TurnReset {} => {
            state.streaming_output_chars = 0;
            state.turn_downloaded_tokens = 0;
            while let Some(index) = stream_tail_index(state)
                && matches!(
                    state.transcript[index],
                    Item::Assistant(_) | Item::Thinking { .. }
                )
            {
                state.transcript.remove(index);
            }
        }
        UiEvent::ToolStarted { call, name, args } => {
            if name == PLAN_TOOL
                && let Some(plan) = PlanDisplay::from_args(&args)
            {
                state.plan = Some(plan);
            }
            // An edit is shown unfolded, as Claude Code shows its diffs: the
            // change is what a reader wants to see, and its result is the
            // hunk diff that says where it landed.
            let collapsed = !state.expand_tools && name != EDIT_TOOL;
            state.transcript.push(Item::Tool(ToolView {
                call,
                args_summary: summarize_args(&name, &args),
                name,
                status: ToolStatus::Running,
                body: None,
                collapsed,
                result_note: None,
            }));
        }
        UiEvent::ToolFinished { call, outcome } => {
            for item in state.transcript.iter_mut().rev() {
                if let Item::Tool(view) = item
                    && view.call == call
                {
                    finish_tool(view, &outcome);
                    break;
                }
            }
        }
        UiEvent::Usage {
            usage,
            turn,
            total_tokens,
        } => {
            state.status.total_tokens = total_tokens;
            state.turn_uploaded_tokens =
                u64::from(usage.input) + u64::from(usage.cache_read) + u64::from(usage.cache_write);
            state.turn_downloaded_tokens = u64::from(usage.output);
            state.status.context_tokens = state.turn_uploaded_tokens + state.turn_downloaded_tokens;
            // The turn's, not the last round's: `/usage` totals this vector,
            // and a turn of many rounds costs all of them.
            state.usage.push(turn);
            state.turn_tokens = Some(turn);
        }
        // The totals on `Usage` already include this; what the vector adds is
        // the ability to say how much of the bill was delegated.
        UiEvent::Delegated { usage } => state.delegated.push(usage),
        UiEvent::TurnEnded { stop } => {
            let summary = turn_summary(state, stop == Stop::Done);
            state.transcript.push(Item::TurnSummary(summary));
            state.streaming = false;
            state.turn_started_at = None;
        }
        UiEvent::Failed { message } => {
            state.streaming = false;
            state.turn_started_at = None;
            state.transcript.push(Item::Error(message));
        }
    }
}

/// Give a thinking block that has just ended its duration: the model has
/// moved on to text, a tool, or the end of the turn.
fn close_thinking(state: &mut TuiState) {
    let Some(started) = state.thinking_started_at.take() else {
        return;
    };
    if let Some(Item::Thinking { duration, .. }) = stream_tail(state) {
        *duration = Some(started.elapsed());
    }
}

/// The newest item that is not a notice: where a stream that a notice
/// interrupted carries on.
fn stream_tail(state: &mut TuiState) -> Option<&mut Item> {
    stream_tail_index(state).map(|index| &mut state.transcript[index])
}

/// The index of [`stream_tail`]'s item.
fn stream_tail_index(state: &TuiState) -> Option<usize> {
    state
        .transcript
        .iter()
        .rposition(|item| !matches!(item, Item::Notice { .. }))
}

/// The line that closes the turn now ending: its time, its tokens, and the
/// edits and failed commands among the calls since its prompt.
fn turn_summary(state: &TuiState, finished: bool) -> TurnSummary {
    let calls = state
        .transcript
        .iter()
        .rev()
        .take_while(|item| !matches!(item, Item::User(_)))
        .filter_map(|item| match item {
            Item::Tool(view) => Some(view),
            _ => None,
        });
    let mut edits = 0;
    let mut failed_commands = 0;
    for view in calls {
        if view.name == EDIT_TOOL && view.status == ToolStatus::Done {
            edits += 1;
        }
        if COMMAND_TOOLS.contains(&view.name.as_str())
            && matches!(view.status, ToolStatus::Failed | ToolStatus::TimedOut)
        {
            failed_commands += 1;
        }
    }
    TurnSummary {
        downloaded: state.turn_tokens.map_or(0, |turn| u64::from(turn.output)),
        edits,
        elapsed: state
            .turn_started_at
            .map(|started| started.elapsed())
            .unwrap_or_default(),
        failed_commands,
        finished,
        uploaded: state.turn_tokens.map_or(0, |turn| {
            u64::from(turn.input) + u64::from(turn.cache_read) + u64::from(turn.cache_write)
        }),
    }
}

/// Close `view` with `outcome`: its status, its body, and the note its row
/// carries.
///
/// **A command that exited non-zero is a failure here**, though its outcome
/// is `Ok`: the tool keeps it `Ok` so the model gets the output (see
/// `tools::reports_failed_exit`), but a row drawn as a green `✓` over a
/// failing test run hid the one thing the reader needed to see.
fn finish_tool(view: &mut ToolView, outcome: &Outcome) {
    let (status, body) = match outcome {
        Outcome::Ok { content }
            if COMMAND_TOOLS.contains(&view.name.as_str()) && reports_failed_exit(content) =>
        {
            (ToolStatus::Failed, Some(content.clone()))
        }
        Outcome::Ok { content } => (ToolStatus::Done, Some(content.clone())),
        Outcome::Denied { reason } => (ToolStatus::Denied, Some(reason.clone())),
        Outcome::Err { message } => (ToolStatus::Failed, Some(message.clone())),
        Outcome::TimedOut => (ToolStatus::TimedOut, None),
    };
    view.result_note = body
        .as_deref()
        .and_then(|body| summarize_result(&view.name, status, body));
    view.status = status;
    view.body = body;
}

/// What a finished call came to, in a few words: the exit code of a failed
/// command, the lines a `read` returned, the matches a `grep` found. `None`
/// where the row already says it all.
fn summarize_result(name: &str, status: ToolStatus, body: &str) -> Option<String> {
    match (name, status) {
        (_, ToolStatus::Failed) if COMMAND_TOOLS.contains(&name) => {
            Some(match failed_exit_code(body) {
                Some(code) => format!("exit {code}"),
                None if reports_failed_exit(body) => "killed".to_string(),
                None => return None,
            })
        }
        ("read", ToolStatus::Done) => Some(count(body.lines().count(), "line", "lines")),
        ("grep", ToolStatus::Done) => Some(summarize_grep(body)),
        _ => None,
    }
}

/// `grep`'s result as a count: matches when its lines are `path:line:text`,
/// files when it listed only paths, and `no matches` for the empty result `rg`
/// reports with exit status 1.
fn summarize_grep(body: &str) -> String {
    let results: Vec<&str> = body
        .lines()
        .filter(|line| !line.trim().is_empty() && !is_annotation_line(line))
        .collect();
    if results.is_empty() {
        return "no matches".to_string();
    }
    let matches = results.iter().filter(|line| is_match_line(line)).count();
    if matches > 0 {
        count(matches, "match", "matches")
    } else {
        count(results.len(), "file", "files")
    }
}

/// Whether a `grep` result line is a match, `path:line:text`, rather than a
/// context line (`path-line-text`) or a bare path.
fn is_match_line(line: &str) -> bool {
    line.split_once(':')
        .and_then(|(_, rest)| rest.split_once(':'))
        .is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// `n` and the noun for it, singular for one.
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    let noun = if n == 1 { one } else { many };
    format!("{n} {noun}")
}

/// A short summary of a tool's arguments: the path for file tools, the command
/// for shell, the pattern for grep, and a trimmed JSON blob for anything else.
/// The goal is a header a person can scan, not a faithful rendering.
///
/// **One line, with its breaks shown.** A header is a single span, and ratatui
/// drops a newline inside a span: `echo a` + newline + `rm -rf build` read as
/// `echo arm -rf build`, a command that never ran, in the line a user scans
/// to judge what did.
///
/// **The precise target, not just its name.** `read server.py` hid which part
/// of the file the model looked at, and `grep def SetVal` where it looked: a
/// `read` names its line range and a `grep` its quoted pattern and path, the
/// way a developer would type them.
pub(crate) fn summarize_args(name: &str, args: &serde_json::Value) -> String {
    let text = |field: &str| args.get(field).and_then(serde_json::Value::as_str);
    let summary = match name {
        "read" => text("path").map(|path| format!("{path}{}", read_range(args))),
        "edit" | "write" => text("path").map(str::to_string),
        "grep" => text("pattern").map(|pattern| {
            let path = text("path").unwrap_or(GREP_DEFAULT_PATH);
            match text("glob") {
                Some(glob) => format!("\"{pattern}\" {path} {glob}"),
                None => format!("\"{pattern}\" {path}"),
            }
        }),
        "shell" => text("command").map(str::to_string),
        _ => None,
    };
    let summary = summary.unwrap_or_else(|| args.to_string());
    truncate(&one_line(&summary), ARGS_SUMMARY_LIMIT)
}

/// A `read`'s line range as `:first-last`, `:first-` when it reads to the end,
/// or nothing for a whole-file read.
fn read_range(args: &serde_json::Value) -> String {
    let number = |field: &str| args.get(field).and_then(serde_json::Value::as_u64);
    match (number("offset"), number("limit")) {
        (None, None) => String::new(),
        (offset, Some(limit)) => {
            let first = offset.unwrap_or(1);
            format!(":{first}-{}", first + limit.saturating_sub(1))
        }
        (Some(offset), None) => format!(":{offset}-"),
    }
}

/// `text` on one line: each line break shown as `⏎`, each tab as a space.
pub(crate) fn one_line(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\n', " ⏎ ")
        .replace('\t', " ")
}

/// Truncate to `limit` characters on a character boundary, with an ellipsis.
pub(crate) fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let end = text
        .char_indices()
        .nth(limit)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    format!("{}…", &text[..end])
}

/// Format a timestamp as a compact relative age: "just now", "5m ago", "2h ago", "3d ago", "2w ago", "3mo ago", "1y ago".
pub fn format_age(time: std::time::SystemTime) -> String {
    format_age_from(time, std::time::SystemTime::now())
}

/// Pure helper for [`format_age`], so relative time formatting is deterministic in tests.
pub fn format_age_from(time: std::time::SystemTime, now: std::time::SystemTime) -> String {
    let compact = format_duration_compact(now.duration_since(time).unwrap_or(Duration::ZERO));
    if compact.is_empty() {
        "just now".to_string()
    } else {
        format!("{compact} ago")
    }
}

/// The compact breakdown [`format_age_from`] adds "ago" to: "5m", "2h", "3d",
/// "2w", "3mo", "1y", or `""` for anything under a second. Also what a
/// [`Notice`]'s own `at` renders as directly (an `Instant`, not a
/// `SystemTime`, so it has no timestamp to hand `format_age` in the first
/// place) -- the same compactness, without implying "ago" for a duration a
/// held notice is still accumulating rather than looking back on.
pub(crate) fn format_duration_compact(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs == 0 {
        String::new()
    } else if secs < SECS_PER_MINUTE {
        format!("{secs}s")
    } else if secs < SECS_PER_HOUR {
        let mins = secs / SECS_PER_MINUTE;
        let rem_secs = secs % SECS_PER_MINUTE;
        if rem_secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem_secs}s")
        }
    } else if secs < SECS_PER_DAY {
        format!("{}h", secs / SECS_PER_HOUR)
    } else if secs < SECS_PER_WEEK {
        format!("{}d", secs / SECS_PER_DAY)
    } else if secs < SECS_PER_MONTH {
        format!("{}w", secs / SECS_PER_WEEK)
    } else if secs < SECS_PER_YEAR {
        format!("{}mo", secs / SECS_PER_MONTH)
    } else {
        format!("{}y", secs / SECS_PER_YEAR)
    }
}

/// Capitalize the first word (the first non-whitespace character) in `text`.
pub(crate) fn capitalize_first(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut capitalized = false;
    for ch in text.chars() {
        if !capitalized && !ch.is_whitespace() {
            for upper in ch.to_uppercase() {
                result.push(upper);
            }
            capitalized = true;
        } else {
            result.push(ch);
        }
    }
    result
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests;
