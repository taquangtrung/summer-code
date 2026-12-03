//! What a session reads at startup: flags, config, credentials, skills, and
//! keys, and the broker built from them.
//!
//! Everything that warns does it here, on stderr, before the TUI takes the
//! screen: a warning printed under the alternate screen is one nobody reads.

use std::error::Error;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::time::Duration;

use engine::{BrokerBuilder, Limits, Prompter, SnapshotSink, Snapshots};
use provider::{Display, Effort, ProviderConfig, ProviderId, UnknownProviderId};
use tokio::sync::mpsc::UnboundedReceiver;
use tools::SkillRegistry;

use crate::advisor::resolve_advisor;
use crate::assemble::EngineParts;
use crate::console::{self, Console};
use crate::flags::{Args, EFFORT_FLAG, MAX_TOOL_CALLS_FLAG, MAX_TURNS_FLAG, TIME_LIMIT_FLAG};
use crate::mode::{self, ExecutionMode, Mode};
use crate::permission::TerminalPrompter;
use crate::read_only_gate::ReadOnlyGate;
use crate::tui::{self, PromptRequest, TuiPrompter};
use crate::{command, config, credentials, keybindings, policy};

// ========================================================================
// Data Structures
// ========================================================================

/// What bootstrap read: the engine's parts, and the frontend's.
pub(crate) struct Bootstrap {
    pub(crate) engine: EngineParts,
    pub(crate) frontend: Frontend,
}

/// What only the frontend driving the engine needs.
pub(crate) struct Frontend {
    /// User-defined slash commands: saved prompts behind a name. Both tiers,
    /// unlike hooks; see [`crate::command`] for why that difference is sound.
    pub(crate) commands: command::Registry,
    /// The cached context window for the startup model, so the statusline shows
    /// `X% ctx (size)` from the first frame even for a live Copilot model.
    pub(crate) context_window: Option<u64>,
    pub(crate) effort: Option<Effort>,
    /// Custom key bindings from `~/.summer/keybindings.json`. Empty when the
    /// file is absent, which is the built-in bindings unchanged.
    pub(crate) keymap: keybindings::Keymap,
    /// How much this session may do without asking, from `--mode`. Already
    /// merged into the policy; kept so the banner can say which mode it is.
    pub(crate) mode: Mode,
    /// Ring the terminal bell / send a desktop notification when a turn ends.
    pub(crate) notify: bool,
    /// The plain line loop rather than the TUI.
    pub(crate) plain: bool,
    pub(crate) policy_text: String,
    /// `None` on the plain path, which prompts on stdin instead.
    pub(crate) prompt_rx: Option<UnboundedReceiver<PromptRequest>>,
    /// The provider the session was built for, or would have been had a
    /// credential existed, so the banner and warnings name the right one.
    pub(crate) provider_id: ProviderId,
    /// Closed while `/mode plan` holds: the broker's evaluator reads it, the
    /// TUI flips it.
    pub(crate) read_only_gate: Arc<AtomicBool>,
    /// `-c`: the newest prior journal to fold in before the first turn.
    pub(crate) resume: Option<PathBuf>,
    /// Where this session's journal lives, so `/sessions`, `/resume`, and
    /// `/status` agree with it.
    pub(crate) sessions_dir: PathBuf,
    /// Pre-write file states, for `/rewind`. Shared with the broker, which is
    /// what fills it.
    pub(crate) snapshots: Arc<Snapshots>,
    pub(crate) statusline: tui::Statusline,
}

// ========================================================================
// Bootstrap Implementations
// ========================================================================

impl Bootstrap {
    /// Read every source the session starts from, and build the broker.
    pub(crate) fn load(args: &Args) -> Result<Self, Box<dyn Error>> {
        // The plain loop is the fallback for anything that is not a real
        // terminal, and the explicit override for someone who wants the line
        // loop on a TTY. The TUI needs raw mode and a writable scrollback; a
        // piped stdout has neither, so `IsTerminal` is the split.
        let plain = args.plain || !io::stdout().is_terminal();
        // Canonical, because the policy root is what every containment check
        // compares against: a root reached through a symlink would make every
        // path under it look like an escape. `dunce` resolves as `std` does but
        // leaves out Windows's `\\?\` prefix when the plain form names the same
        // file, which keeps every path derived from `cwd` readable.
        let cwd = dunce::canonicalize(std::env::current_dir()?)?;

        // Read ahead of the mode and the provider: a stored `mode` or
        // `provider` preference is the fallback for `--mode`, `--provider` and
        // `--model`.
        let config = config::load(&cwd)?;
        let mode = resolve_mode(args, &config)?;
        let limits = resolve_limits(args)?;
        // Resolved before this session's own (empty) journal is opened, or
        // "newest" would be the file just made.
        let resume = if args.continue_session {
            continued_journal(&cwd)
        } else {
            None
        };
        let policy = policy::load(&cwd, mode)?;
        let policy_text = policy::render_policy(&policy);

        let provider_id = resolve_provider_id(args, &config)?;
        let model = args.model.clone().or_else(|| {
            config
                .provider
                .as_ref()
                .and_then(|prefs| prefs.model.clone())
        });
        let preferences = config.provider.as_ref();
        // Off is the default, so a stored effort that no longer parses is
        // ignored rather than fatal; a mistyped flag is not, as with `--mode`.
        let effort = match &args.effort {
            Some(name) => Some(Effort::parse(name).ok_or_else(|| {
                format!("{EFFORT_FLAG}: unknown effort `{name}` (low, medium, high, xhigh, max)")
            })?),
            None => preferences
                .and_then(|prefs| prefs.effort.as_deref())
                .and_then(Effort::parse),
        };
        let context_window = preferences.and_then(|prefs| prefs.context_window);
        // Building the provider itself waits for the runtime, since its HTTP
        // client wants a reactor; only the config is resolved here.
        let provider_config = credentials::credential_for(provider_id)?
            .map(|auth| ProviderConfig::for_profile(provider_id.profile(), model.as_deref(), auth))
            .transpose()?
            .map(|config| {
                if args.show_thinking {
                    config.with_display(Display::Summarized)
                } else {
                    config
                }
            });
        if provider_config.is_none() {
            warn_no_credential(provider_id);
        }
        let advisor = resolve_advisor(args.advisor.as_deref(), config.advisor.as_ref())?;
        // One shell for the whole session: the `shell` tool and the command
        // statusline must agree, or a line written for one is run by the other.
        let shell = config::shell(&config);
        let statusline =
            tui::Statusline::from_config(config.tui.status_line.as_ref(), shell.clone());
        let notify = config.notify_enabled();
        let skills = match policy::config_dir() {
            Some(dir) => SkillRegistry::load(&dir.join("skills")),
            None => SkillRegistry::empty(),
        };
        // The skill gate is checked against the registry just loaded.
        let hooks = config::hook_set(&config.hooks);
        let skill_gate = config::skill_gate(&config.skills, &skills);
        let keymap = keymap(args, &config);
        let commands = command::Registry::load(
            policy::config_dir()
                .map(|dir| dir.join(command::USER_COMMANDS))
                .as_deref(),
            &cwd.join(command::PROJECT_COMMANDS),
        );

        // The broker holds the sender; the engine owns the receiver and drains
        // it before every ToolResult.
        let (decisions, permissions) = channel();
        // The TUI cannot share stdin with a raw-mode UI, so it routes prompts
        // through a channel the driver answers; the plain loop prompts on the
        // terminal.
        let (prompter, prompt_rx): (Box<dyn Prompter>, Option<_>) = if plain {
            let console: Arc<dyn Console> = Arc::new(console::Stdin);
            (Box::new(TerminalPrompter::new(console)), None)
        } else {
            let (tui_prompter, rx) = TuiPrompter::new();
            (Box::new(tui_prompter), Some(rx))
        };

        // Journals and snapshots live in the central per-project store
        // (`~/.summer/projects/<encoded-root>/`), so nothing session-generated
        // lands in the repository.
        let sessions_dir = policy::journal_dir(&cwd);
        migrate_local_store(&cwd);
        let snapshot_store = policy::project_store_dir(&cwd)
            .map(|store| store.join("snapshots"))
            .unwrap_or_else(|| cwd.join(".summer").join("snapshots"));
        let snapshots = Arc::new(Snapshots::open(&cwd, &snapshot_store));
        let read_only_gate = Arc::new(AtomicBool::new(
            ExecutionMode::from(mode) == ExecutionMode::Plan,
        ));
        let evaluator = ReadOnlyGate::new(Arc::clone(&read_only_gate), policy::plan_overlay(&cwd)?);
        let broker = BrokerBuilder::new(policy)
            .evaluator(Box::new(evaluator))
            .prompter(prompter)
            .snapshots(Arc::clone(&snapshots) as Arc<dyn SnapshotSink>)
            .decisions(decisions)
            .build();

        Ok(Self {
            engine: EngineParts {
                advisor,
                broker,
                cwd,
                effort,
                hooks,
                limits,
                mcp_servers: config.mcp_servers.clone(),
                mode,
                permissions,
                provider_config,
                provider_id,
                sessions_dir: sessions_dir.clone(),
                shell,
                skill_gate,
                skills,
            },
            frontend: Frontend {
                commands,
                context_window,
                effort,
                keymap,
                mode,
                notify,
                plain,
                policy_text,
                prompt_rx,
                provider_id,
                read_only_gate,
                resume,
                sessions_dir,
                snapshots,
                statusline,
            },
        })
    }
}

// ========================================================================
// Functions
// ========================================================================

/// `--provider`, then the stored preference, then Anthropic. A flag typo
/// refuses to start; a stale stored preference warns and falls back, as
/// `config::shell` does for an unknown shell, since a config file is not
/// something the user is typing in the moment.
fn resolve_provider_id(args: &Args, config: &config::Config) -> Result<ProviderId, Box<dyn Error>> {
    if let Some(value) = &args.provider {
        return value
            .parse::<ProviderId>()
            .map_err(|error: UnknownProviderId| -> Box<dyn Error> { error.into() });
    }
    let Some(prefs) = config.provider.as_ref() else {
        return Ok(ProviderId::Anthropic);
    };
    match prefs.id.parse() {
        Ok(id) => Ok(id),
        Err(_) => {
            eprintln!(
                "summer: unknown provider `{}` in config's `provider.id`; using anthropic. \
                 Known providers: {}.",
                prefs.id,
                credentials::known_provider_names()
            );
            Ok(ProviderId::Anthropic)
        }
    }
}

/// `--mode`, then the stored `mode` preference, then [`Mode::Default`].
///
/// `to_string` rather than `?`: `main` renders a boxed error with `Debug`, and
/// this one's `Debug` is a tuple struct while its `Display` lists the modes that
/// would have worked.
fn resolve_mode(args: &Args, config: &config::Config) -> Result<Mode, Box<dyn Error>> {
    match &args.mode {
        Some(name) => name
            .parse()
            .map_err(|error: mode::UnknownMode| error.to_string().into()),
        None => Ok(config.mode.unwrap_or_default()),
    }
}

/// The default limits, with `--max-turns`, `--max-tool-calls`, and
/// `--time-limit` applied.
fn resolve_limits(args: &Args) -> Result<Limits, Box<dyn Error>> {
    let mut limits = Limits::defaults();
    if let Some(value) = &args.max_turns {
        limits.max_turns = positive(MAX_TURNS_FLAG, value)?;
    }
    if let Some(value) = &args.max_tool_calls {
        limits.max_tool_calls = positive(MAX_TOOL_CALLS_FLAG, value)?;
    }
    if let Some(value) = &args.time_limit {
        limits.time_limit = Some(Duration::from_secs(u64::from(positive(
            TIME_LIMIT_FLAG,
            value,
        )?)));
    }
    Ok(limits)
}

/// `value` as a count above zero, or an error naming `flag`: a limit of zero
/// would stop every turn before it started.
fn positive(flag: &str, value: &str) -> Result<u32, Box<dyn Error>> {
    match value.parse::<u32>() {
        Ok(count) if count > 0 => Ok(count),
        _ => Err(format!("{flag} expects a whole number above zero, not `{value}`").into()),
    }
}

/// The key bindings: `~/.summer/keybindings.json`, its style overridden by the
/// config's, then by `--keymap`.
///
/// **User tier only.** A binding names an action from a fixed enum, so repo
/// content cannot make one run anything, but `Exit` is in that enum, and a
/// project file binding every key to it would make the session unusable on a
/// freshly cloned repository.
fn keymap(args: &Args, config: &config::Config) -> keybindings::Keymap {
    let mut keymap = policy::config_dir()
        .map(|dir| keybindings::Keymap::load_from_dir(&dir))
        .unwrap_or_default();
    if keymap.style().is_none()
        && let Some(style) = config.tui.keymap_style()
    {
        keymap.set_style(style);
    }
    if let Some(style) = &args.keymap {
        keymap.set_style(style.clone());
    }
    keymap
}

/// The journal `-c` continues, or `None` with a notice when there is nothing
/// to continue, so the flag is never a silent no-op.
fn continued_journal(cwd: &Path) -> Option<PathBuf> {
    let dir = policy::journal_dir(cwd);
    let newest = newest_journal(&dir);
    if newest.is_none() {
        eprintln!(
            "summer: nothing to continue (no previous session at {}); starting fresh",
            dir.display()
        );
    }
    newest
}

/// Say that the session starts without a credential, and how to give it one.
fn warn_no_credential(provider_id: ProviderId) {
    let profile = provider_id.profile();
    let env_names = profile
        .env_vars
        .iter()
        .map(|var| var.name)
        .collect::<Vec<_>>()
        .join(" or ");
    eprintln!(
        "summer: no credential for {} ({env_names} not set, and nothing stored via \
         `/login {}`). Starting the session anyway; model turns will fail until you \
         set one and restart.",
        profile.label,
        profile.id.as_str()
    );
}

/// The newest non-empty journal in a sessions directory, by modified time:
/// what `-c` continues. Empty files are skipped: the just-created journal of a
/// starting session is empty, and continuing it would fold nothing.
fn newest_journal(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "jsonl")
                && std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0)
        })
        .max_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH)
        })
}

/// Move an in-project store (`<cwd>/.summer/{sessions,snapshots}`) into the
/// central per-project store, once: only when the in-project directory exists
/// and the central one does not, so a migrated machine never re-copies and a
/// fresh clone never creates anything. `rename` first; across filesystems it
/// falls back to a recursive copy and leaves the original in place, since
/// losing history silently is worse than a stale directory. Best-effort
/// throughout: a store that cannot move still works where it is, and the
/// outcome is said out loud either way.
fn migrate_local_store(cwd: &Path) {
    let Some(central) = policy::project_store_dir(cwd) else {
        return;
    };
    for name in ["sessions", "snapshots"] {
        let local = cwd.join(".summer").join(name);
        let target = central.join(name);
        if !local.is_dir() || target.exists() {
            continue;
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::rename(&local, &target) {
            Ok(()) => {
                eprintln!("summer: moved .summer/{name} to {}", target.display());
            }
            Err(rename_error) => match copy_dir_recursive(&local, &target) {
                Ok(()) => eprintln!(
                    "summer: copied .summer/{name} to {} (the original is left in place; \
                     delete it once the copy checks out: {rename_error})",
                    target.display()
                ),
                Err(copy_error) => {
                    eprintln!(
                        "summer: could not move .summer/{name} to {} ({rename_error}, then \
                         {copy_error}); it stays where it is and keeps working",
                        target.display()
                    );
                }
            },
        }
    }
}

/// Recursive directory copy, for the cross-filesystem migration fallback.
/// Files and directories only (no symlink chasing: a store holds plain files).
fn copy_dir_recursive(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_flag_takes_only_a_count_above_zero() {
        assert_eq!(positive(MAX_TURNS_FLAG, "200").unwrap(), 200);
        // Zero would stop every turn before it started; a typo must not read as
        // the default.
        for bad in ["0", "-3", "many", ""] {
            let error = positive(MAX_TURNS_FLAG, bad).unwrap_err().to_string();
            assert!(error.contains(MAX_TURNS_FLAG), "{error}");
        }
    }

    #[test]
    fn time_limit_parses_seconds_and_rejects_zero() {
        let mut args = Args {
            time_limit: Some("900".to_string()),
            ..Args::default()
        };
        assert_eq!(
            resolve_limits(&args).unwrap().time_limit,
            Some(Duration::from_secs(900))
        );

        for bad in ["0", "-5", "soon", ""] {
            args.time_limit = Some(bad.to_string());
            let error = resolve_limits(&args).unwrap_err().to_string();
            assert!(error.contains(TIME_LIMIT_FLAG), "{error}");
        }
    }
}
