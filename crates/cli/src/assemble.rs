//! Building a session's engine from what bootstrap read, apart from the
//! frontend that drives it.
//!
//! The TUI, the plain loop, and a headless `--print` run all drive the engine
//! [`build`] returns, and a subagent starts from the same project context, so
//! a session answers to the same prompt and the same tools whichever of them
//! runs it.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use engine::{
    Broker, Engine, EngineBuilder, HookSet, Limits, PermissionRecord, SYSTEM_PROMPT, SkillGate,
    UiEvent,
};
use journal::{JournalSink, SessionId, WriterSink};
use provider::{Effort, Provider, ProviderConfig, ProviderId, Unconfigured, transport};
use tokio::sync::mpsc::UnboundedReceiver;
use tools::{Builtin, Dispatcher, ShellSpec, SkillRegistry, ToolSource};

use crate::advisor::{Advisor, AdvisorSetup};
use crate::discovery::LANGUAGES;
use crate::mode::Mode;
use crate::{config, discovery, mcp, rules, subagent};

// ========================================================================
// Data Structures
// ========================================================================

/// What an engine is built from: the part of bootstrap no frontend needs.
pub(crate) struct EngineParts {
    /// The model the `advise` tool consults, or `None` for no such tool.
    pub(crate) advisor: Option<AdvisorSetup>,
    pub(crate) broker: Broker,
    pub(crate) cwd: PathBuf,
    /// The persisted reasoning effort, in effect from the first turn.
    pub(crate) effort: Option<Effort>,
    pub(crate) hooks: HookSet,
    /// The runaway guard's ceilings, from the defaults and the command line.
    pub(crate) limits: Limits,
    /// External MCP servers, started here because discovery wants the runtime.
    pub(crate) mcp_servers: Vec<config::McpServerConfig>,
    pub(crate) mode: Mode,
    /// The broker's decisions, for the engine to drain.
    pub(crate) permissions: Receiver<PermissionRecord>,
    /// `None` when no credential is set; the session still starts.
    pub(crate) provider_config: Option<ProviderConfig>,
    pub(crate) provider_id: ProviderId,
    pub(crate) sessions_dir: PathBuf,
    pub(crate) shell: ShellSpec,
    pub(crate) skill_gate: SkillGate,
    pub(crate) skills: SkillRegistry,
}

/// What the frontend driving the engine asks of it.
#[derive(Clone, Copy)]
pub(crate) struct EngineOptions {
    /// Stream [`UiEvent`]s to the frontend as the turn runs. Off unless read:
    /// a dropped receiver turns every emit into a failed send.
    pub(crate) events: bool,
    /// Title the session for the `/resume` picker. Off for a one-shot headless
    /// run, which has no picker asking what it was about.
    pub(crate) titles: bool,
}

/// A built engine, and what its frontend needs to show about it.
pub(crate) struct Assembled {
    pub(crate) engine: Engine,
    /// The provider's label, or `unconfigured` without a credential.
    pub(crate) provider_name: &'static str,
    /// The turn's events, when [`EngineOptions::events`] asked for them.
    pub(crate) events: Option<UnboundedReceiver<UiEvent>>,
}

// ========================================================================
// Functions
// ========================================================================

/// Build the engine a session runs: its provider, prompt, tools, and journal.
pub(crate) async fn build(
    parts: EngineParts,
    options: EngineOptions,
) -> Result<Assembled, Box<dyn Error>> {
    let EngineParts {
        advisor,
        broker,
        cwd,
        effort,
        hooks,
        limits,
        mcp_servers,
        mode,
        permissions,
        provider_config,
        provider_id,
        sessions_dir,
        shell,
        skill_gate,
        skills,
    } = parts;

    // Which client speaks to which profile is `provider::transport`'s to know;
    // this decides only what to do without a credential. A session still starts
    // in that case, with a provider that explains itself on the first turn.
    let (provider, provider_name): (Box<dyn Provider>, &'static str) = match provider_config.clone()
    {
        Some(config) => (transport(provider_id, config), provider_id.profile().label),
        None => (Box::new(Unconfigured::new()), "unconfigured"),
    };
    let system_prompt = system_prompt(&cwd, &skills, mode);

    // Shared with the sub-sessions the `subagent` tool runs: a subagent is the
    // same user doing the same work, so it answers to the same policy and
    // inherits the grants already given rather than re-asking for them.
    let broker = Arc::new(broker);
    let mut builtin = Builtin::with_shell(shell.clone());
    if !skills.is_empty() {
        builtin = builtin.with_skill(Arc::new(skills));
    }
    // Offered only when a sub-session could run: without a credential there is
    // nothing to delegate to. The runner gets the sending half, the engine the
    // receiving one, so what a sub-session spends reaches the counter that
    // guards this one.
    let (spent, delegated) = channel();
    if let Some(config) = provider_config {
        builtin = builtin.with_subagent(Arc::new(subagent::Nested::new(
            Arc::clone(&broker),
            subagent::Context {
                cwd: cwd.clone(),
                mode,
                sessions_dir: sessions_dir.clone(),
                shell,
            },
            config,
            provider_id,
            spent,
        )));
    }
    // Offered only when an advisor resolved with a credential, for the reason
    // `subagent` is offered only when it can run. The spend channel is the same
    // shape as the subagent's, and journaled as its own record kind.
    let (advice_spent, advised) = channel();
    if let Some(setup) = advisor {
        builtin = builtin.with_advisor(Arc::new(Advisor::new(setup, advice_spent)));
    }
    // External tools last, so a name a server chose can never be the one the
    // dispatcher keeps: discovery namespaces every remote tool under its
    // server, and `Dispatcher::new` still refuses a duplicate.
    let mut tools = builtin.tools();
    tools.extend(mcp::connect(&mcp_servers, &broker, &cwd).await);
    let dispatcher = Dispatcher::new(tools)?;
    let (sink, path) = open_journal(&sessions_dir, "")?;
    eprintln!("[session: {}]", crate::platform::display_path(&path));

    let mut builder = EngineBuilder::new(
        cwd,
        system_prompt,
        provider,
        dispatcher,
        broker,
        sink,
        permissions,
    )
    .limits(limits)
    .hooks(hooks)
    .delegated(delegated)
    .advised(advised)
    .skill_gate(skill_gate)
    // Every real session, headless included: a long run overflows the window
    // the same way an interactive one does. Safe because nothing here replays
    // a recorded journal; `bench --replay` builds its own engine and leaves
    // this off, which keeps positional replay aligned.
    .summarize_compactions();
    let mut events = None;
    if options.events {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        events = Some(rx);
        builder = builder.observer(tx);
    }
    if options.titles {
        builder = builder.title_sessions();
    }
    let mut engine = builder.build()?;
    engine.set_effort(effort);

    Ok(Assembled {
        engine,
        provider_name,
        events,
    })
}

/// The system prompt a session starts from: the base prompt, the skill
/// catalog, and the project's context.
fn system_prompt(cwd: &Path, skills: &SkillRegistry, mode: Mode) -> String {
    let mut prompt = SYSTEM_PROMPT.to_string();
    // The catalog goes in the prompt so the model knows what exists; the
    // `skill` tool loads a body from the registry already in memory.
    if !skills.is_empty() {
        let languages = discovery::project_languages(cwd);
        prompt.push_str("\n\n");
        prompt.push_str(&skills.catalog(|name| for_project(name, &languages)));
    }
    prompt.push_str(&project_context(cwd, mode));
    prompt
}

/// Whether a skill named `name` belongs in the catalog of a project using
/// `languages`: yes, unless its name starts with a language (`go-testing`, by
/// the [`LANGUAGES`] names) the project has no files in.
fn for_project(name: &str, languages: &BTreeSet<&str>) -> bool {
    let prefix = name.split('-').next().unwrap_or_default();
    let names_a_language = LANGUAGES.iter().any(|(language, _)| *language == prefix);
    !names_a_language || languages.contains(prefix)
}

/// What every session in `cwd` is told about the project, a subagent's too:
/// its rules, its environment, and the mode the session runs in.
pub(crate) fn project_context(cwd: &Path, mode: Mode) -> String {
    let mut context = String::new();
    if let Some((rule_name, rule_content)) = rules::load_project_rules(cwd) {
        tracing::info!("loaded project rules from {rule_name}");
        context.push_str(&rule_content);
    }
    if let Some(env_summary) = discovery::detect_environment(cwd) {
        tracing::info!("detected project environment and recommended tools");
        context.push_str(&env_summary);
    }
    // A constrained mode has to say so. The policy already refuses, but a model
    // that cannot tell a deliberate mode from a broken workspace keeps trying
    // the same edit, and reports the refusals as the task failing.
    if let Some(note) = mode.prompt_note() {
        context.push_str(note);
    }
    context
}

/// Open a new append-only journal in `dir`, named for a fresh session id and
/// `suffix`.
pub(crate) fn open_journal(
    dir: &Path,
    suffix: &str,
) -> Result<(Box<dyn JournalSink>, PathBuf), Box<dyn Error>> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}{suffix}.jsonl", SessionId::new()));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    Ok((Box::new(WriterSink::new(file)), path))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skill_for_a_language_the_project_lacks_is_left_out() {
        let rust = BTreeSet::from(["rust"]);
        assert!(for_project("rust-testing", &rust));
        assert!(!for_project("go-testing", &rust));
        assert!(
            for_project("code-review", &rust),
            "a language-neutral skill stays"
        );
    }

    #[test]
    fn the_project_context_carries_the_rules_and_the_mode() {
        // A subagent built without it ignored the project's rules and, in plan
        // mode, was never told its edits would be refused.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Rule: never push").unwrap();

        let context = project_context(dir.path(), Mode::Plan);

        assert!(context.contains("Rule: never push"), "{context}");
        assert!(
            context.contains(Mode::Plan.prompt_note().unwrap()),
            "{context}"
        );
    }
}
