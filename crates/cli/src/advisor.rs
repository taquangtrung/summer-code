//! Consulting the advisor model: the half of the `advise` tool that `tools`
//! cannot hold.
//!
//! **One provider turn, no tools, no engine.** This reuses `subagent.rs`'s
//! seam and none of its loop: the advisor answers from the brief it was sent,
//! and an advisor that could explore would be a second agent with its own
//! growing context, which is the cost the tool exists to remove. See
//! `docs/ADVISOR.md`.
//!
//! **The advisor's settings are fixed here, not inherited from the session.**
//! It is a different provider and model from the executor, so the session's
//! `--effort` and `--show-thinking` say nothing about it. It runs at `medium`
//! unless its config entry says otherwise: that is the setting that matched
//! Claude Code's cost on the Sonnet runs, where an unset effort let the API's
//! default spend several times as much on the same answer.
//!
//! Its spend goes back to the engine on a channel, for the reason a subagent's
//! does, and is journaled as an `advised` record naming the provider and model,
//! so a reader can price it apart from the executor's turns.

use std::error::Error;
use std::sync::mpsc::Sender;

use async_trait::async_trait;
use engine::AdvisedRun;
use futures_util::StreamExt;
use journal::{StopReason, Usage};
use provider::{
    Effort, Provider, ProviderConfig, ProviderId, Role, StreamEvent, TurnBlock, TurnMessage,
    TurnRequest, UnknownProviderId, transport,
};
use tools::AdviceRunner;

use crate::config::AdvisorConfig;
use crate::credentials;
use crate::flags::ADVISOR_FLAG;

// ========================================================================
// Constants
// ========================================================================

/// What the advisor is told it is for, and what to send back.
const ADVISOR_PROMPT: &str = include_str!("../prompts/advisor.md");

/// The effort an advisor runs at when its config entry names none.
const DEFAULT_EFFORT: Effort = Effort::Medium;

/// The output ceiling one consult may ask for.
///
/// The visible answer is capped at about 1.5K tokens by the instructions, not
/// here: this is the headroom for the thinking in front of it. Lower than the
/// session default, because an advisor that needs more than this to answer one
/// question is not answering the question it was asked.
const ADVISOR_MAX_TOKENS: u32 = 32_000;

/// What a consult that hit [`ADVISOR_MAX_TOKENS`] says before its text, so the
/// executor does not take a cut-off answer as complete.
const CUT_OFF_NOTE: &str = "[the advisor's answer was cut off at its output limit]\n\n";

// ========================================================================
// Data Structures
// ========================================================================

/// Which advisor to build, resolved from the flag or the config at startup.
pub(crate) struct AdvisorSetup {
    pub(crate) config: ProviderConfig,
    pub(crate) provider_id: ProviderId,
}

/// The advisor, ready to consult.
pub(crate) struct Advisor {
    /// Built once: unlike a sub-session's, the advisor's provider carries no
    /// conversation, so one transport serves every consult.
    provider: Box<dyn Provider>,
    provider_id: ProviderId,
    /// Where each consult's spend is reported, for the engine to journal.
    spent: Sender<AdvisedRun>,
}

// ========================================================================
// Advisor Implementations
// ========================================================================

impl Advisor {
    /// Build the advisor's transport. Needs the runtime, since the HTTP client
    /// wants a reactor; the frontend calls this from `assemble::build`.
    pub(crate) fn new(setup: AdvisorSetup, spent: Sender<AdvisedRun>) -> Self {
        Self {
            provider: transport(setup.provider_id, setup.config),
            provider_id: setup.provider_id,
            spent,
        }
    }

    /// One advisor turn, reduced to its visible text, its stop, and its usage.
    async fn consult(&self, prompt: &str) -> Result<Consult, String> {
        let request = TurnRequest {
            messages: vec![TurnMessage {
                content: vec![TurnBlock::Text(prompt.to_string())],
                role: Role::User,
            }],
            system: ADVISOR_PROMPT.to_string(),
            tools: Vec::new(),
        };
        let mut stream = self
            .provider
            .turn(request)
            .await
            .map_err(|error| error.to_string())?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event {
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                // The provider re-sent the request whole; the dead attempt's
                // text is not part of the answer.
                StreamEvent::TurnRestarted => text.clear(),
                StreamEvent::TurnEnd(end) => {
                    return Ok(Consult {
                        stop: end.stop,
                        text,
                        usage: end.usage,
                    });
                }
                StreamEvent::BlockEnd
                | StreamEvent::ThinkingDelta(_)
                | StreamEvent::ToolCallDelta(_)
                | StreamEvent::ToolCallStart(_) => {}
            }
        }
        Err("the advisor's response ended before it finished".into())
    }
}

/// What one advisor turn produced.
struct Consult {
    stop: StopReason,
    text: String,
    usage: Usage,
}

#[async_trait]
impl AdviceRunner for Advisor {
    async fn advise(&self, prompt: &str) -> Result<String, String> {
        let consult = self.consult(prompt).await?;
        // Reported before the answer is judged: a refusal or an empty answer
        // was still paid for. A closed channel means the engine is gone.
        let _ = self.spent.send(AdvisedRun {
            model: self.provider.model().to_string(),
            provider: self.provider_id.as_str().to_string(),
            usage: consult.usage,
        });
        let text = consult.text.trim();
        match consult.stop {
            StopReason::Refusal { .. } => Err("the advisor refused to answer".into()),
            _ if text.is_empty() => Err("the advisor answered with no text".into()),
            StopReason::MaxTokens => Ok(format!("{CUT_OFF_NOTE}{text}")),
            StopReason::EndTurn
            | StopReason::PauseTurn
            | StopReason::StopSequence
            | StopReason::ToolUse => Ok(text.to_string()),
        }
    }
}

// ========================================================================
// Functions
// ========================================================================

/// The advisor this session consults: `--advisor`, then the config's
/// `advisor` entry, then none.
///
/// **A flag is checked, a config entry is trusted to be stale.** A mistyped
/// `--advisor` refuses to start, as `--provider` does, because a benchmark arm
/// that silently ran without its advisor measures the wrong thing. A config
/// entry naming an unknown provider or one with no credential warns and offers
/// no `advise` tool: the session the user started still runs.
pub(crate) fn resolve_advisor(
    flag: Option<&str>,
    entry: Option<&AdvisorConfig>,
) -> Result<Option<AdvisorSetup>, Box<dyn Error>> {
    if let Some(value) = flag {
        let Some((provider, model)) = value.split_once('/') else {
            return Err(format!("{ADVISOR_FLAG} expects <provider>/<model>, not `{value}`").into());
        };
        let provider_id = provider
            .parse::<ProviderId>()
            .map_err(|error: UnknownProviderId| format!("{ADVISOR_FLAG}: {error}"))?;
        return match advisor_config(provider_id, Some(model), DEFAULT_EFFORT)? {
            Some(config) => Ok(Some(AdvisorSetup {
                config,
                provider_id,
            })),
            None => Err(format!(
                "{ADVISOR_FLAG}: no credential for {}; set one or drop the flag",
                provider_id.profile().label
            )
            .into()),
        };
    }

    let Some(entry) = entry else {
        return Ok(None);
    };
    let Ok(provider_id) = entry.provider.parse::<ProviderId>() else {
        eprintln!(
            "summer: unknown provider `{}` in config's `advisor.provider`; no advisor this \
             session. Known providers: {}.",
            entry.provider,
            credentials::known_provider_names()
        );
        return Ok(None);
    };
    let effort = match entry.effort.as_deref() {
        None => DEFAULT_EFFORT,
        Some(name) => Effort::parse(name).unwrap_or_else(|| {
            eprintln!(
                "summer: unknown effort `{name}` in config's `advisor.effort`; using {}.",
                DEFAULT_EFFORT.as_str()
            );
            DEFAULT_EFFORT
        }),
    };
    match advisor_config(provider_id, entry.model.as_deref(), effort)? {
        Some(config) => Ok(Some(AdvisorSetup {
            config,
            provider_id,
        })),
        None => {
            eprintln!(
                "summer: no credential for the advisor's provider, {}; no advisor this session.",
                provider_id.profile().label
            );
            Ok(None)
        }
    }
}

/// The advisor's provider config, or `None` when its provider has no
/// credential.
fn advisor_config(
    provider_id: ProviderId,
    model: Option<&str>,
    effort: Effort,
) -> Result<Option<ProviderConfig>, Box<dyn Error>> {
    let Some(auth) = credentials::credential_for(provider_id)? else {
        return Ok(None);
    };
    let config = ProviderConfig::for_profile(provider_id.profile(), model, auth)?
        .with_effort(effort)
        .with_max_tokens(ADVISOR_MAX_TOKENS);
    Ok(Some(config))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mistyped_advisor_flag_refuses_to_start() {
        // A benchmark arm that ran without its advisor because of a typo would
        // be scored as the advised arm and measure the cheap one.
        let unsplit = resolve_advisor(Some("glm-5.4"), None)
            .err()
            .expect("an error");
        assert!(
            unsplit.to_string().contains("<provider>/<model>"),
            "{unsplit}"
        );
        assert!(resolve_advisor(Some("nope/glm-5.4"), None).is_err());
    }

    #[test]
    fn a_stale_advisor_entry_is_a_warning_not_a_dead_session() {
        // A config file is not typed in the moment; the session the user asked
        // for still starts, without the tool.
        let entry = AdvisorConfig {
            effort: None,
            model: Some("glm-5.4".into()),
            provider: "nope".into(),
        };
        assert!(matches!(resolve_advisor(None, Some(&entry)), Ok(None)));
    }
}
