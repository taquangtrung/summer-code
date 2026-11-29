# Advisor: A Cheap Executor With a Frontier Consult

This document designs an `advise` tool: a session driven by a cheap model that can ask a frontier model for a design or a diagnosis, with the context for each side built so that neither burns tokens. Section 9 says which parts are built and which are deferred. The numbers it argues from are Harbor runs on Terminal-Bench 2.1, recorded under `bench/harbor/jobs/`.

## 1. Why

Two measurements, on the same four hard tasks (`schemelike-metacircular-eval`, `regex-chess`, `cobol-modernization`, `make-mips-interpreter`) at three attempts each:

| Run | Solved | Rounds | Output cost | Context cost |
| --- | --- | --- | --- | --- |
| Sonnet 5.5 alone (`ab-baseline-sonnet`) | 12/12 | 165 | $3.50 | $2.83 |
| Haiku 4.5 alone (`ab-baseline-haiku`) | 3/12 | 816 | $2.75 | $5.32 |

* **The frontier model's spend is one round.** On a hard task 70 to 96% of Sonnet's output is a single design round, where it works out the whole approach before running anything. The rounds around it are cheap edit, run, read loops of 100 to 600 tokens.
* **The cheap model's spend is failure.** 75% of Haiku's cost went to tasks it never solved, and it failed the same three tasks in every attempt. Its cost is mostly context: about 50K prompt tokens re-read on each of 68 rounds per trial.
* **Instructions do not substitute for the design.** Telling the cheap model to probe and iterate (the `ab-nudge-*` runs) made Haiku 37% more expensive with no extra passes. A cheap model needs a better input, not more process.

So the frontier model is bought for the one thing it is uniquely good at, and the cheap model does the loop.

## 2. The Two Roles

* **Executor:** the session's own model, for example `glm-5.3-flash` or Haiku. It owns the conversation, the tools, the journal, and every edit. Nothing about the session changes except that it has one more tool.
* **Advisor:** a second provider and model, for example `glm-5.4` or Sonnet, reached only through `advise`. It sees a brief, not the conversation; it has no tools; it answers once per call.

The advisor having no tools is the cost guard. An advisor that can explore is a second agent with its own round loop and its own growing context, which is the cost this design exists to remove. If the brief is missing something, the advisor says what, and the executor fetches it and asks again.

## 3. The Brief

The harness builds the brief from what summer already records, rather than asking the executor to summarize. A cheap model's summary is cheap to write and leaves out what matters. Sections go in this order, most stable first, so that a second consult in the same session reads the prefix from cache:

1. **Advisor instructions:** a fixed prompt saying what to return (section 4). Identical on every call.
2. **The task:** the first user message, verbatim. The compaction code already keeps it for the same reason (`crates/engine/src/context/mod.rs`).
3. **Structure of the files involved:** `query::extract_skeleton` over the files the session has read or edited, which gives signatures and layout at a fraction of the source. Full text only for a file the executor names in its question.
4. **What has been tried:** the plan steps and their status, then one line per edit and command from the journal, with no tool output.
5. **The current diff:** what the session has changed, from the broker's snapshots (`crates/engine/src/snapshot.rs`).
6. **The last failing check:** the command and the tail of its output, capped at about 50 lines. This is the evidence the diagnosis rests on.
7. **The question:** the executor's own words, one or two sentences, passed as the tool's argument.

Target size is 10K to 20K tokens. At frontier input prices that is a few cents a consult, small next to what the advisor writes.

## 4. The Advice

What the advisor writes is the expensive half, so it is bounded three ways:

* **Effort `medium`.** The Sonnet gap against Claude Code was this setting: Claude Code sends `medium` and summer sent none, so the API's default applied.
* **A design or a diagnosis, not code.** The approach, the decisions that matter, the trap to avoid, and what to run to check it. The executor can write the code once it knows what to write.
* **A cap on the visible answer,** about 1.5K tokens, stated in the instructions and enforced with `max_tokens` headroom for thinking.

The advice is returned as the tool result and then **pinned**: stale-output clearing and compaction leave it in place, so the executor does not drift back to its first idea three compactions later.

## 5. Keeping the Executor Small

The executor's cost is context size times rounds, so both are bounded:

* **Compact earlier for a cheap model.** Clearing starts at 40K tokens today (`CLEAR_TRIGGER_TOKENS`); a cheap executor should compact near 30K rather than near the full window, since every round re-reads all of it.
* **A stuck trigger.** Several rounds in a row with no change in the last check's result, the same edit failing twice, or a spend threshold crossed: the harness tells the executor to consult, and if it has already consulted twice, to stop and report. This is what turns Haiku's 68 rounds per failed trial into a handful.

## 6. Where It Lives

* **`tools::advise`:** the tool's schema and a seam trait, `AdviceRunner`, in the same shape as `SubagentRunner`, since `tools` cannot build a provider.
* **`cli`:** the runner. It builds the advisor's `ProviderConfig` from the config entry below, assembles the brief, and makes one `Provider::turn` call. It reuses `subagent.rs`'s pattern but not its engine, since there is no loop to run.
* **Config:** an `advisor` entry in `~/.summer/config.json` naming a provider and model. The tool is offered to the model only when the entry exists and its credential resolves, as `subagent` is offered only when one can run.
* **Journal:** the brief's digest and size, the advice, and the advisor's usage on their own record, so `bench` and the Harbor adapter can report the advisor's cost apart from the executor's.
* **Harbor adapter:** `--ak advisor=<provider>/<model>`, and cost reported per role.

## 7. Experiment

The same four tasks at three attempts, against baselines that already exist or are running:

| Arm | Executor | Advisor |
| --- | --- | --- |
| Frontier alone | `glm-5.4` | none |
| Cheap alone | `glm-5.3-flash` | none |
| Advised | `glm-5.3-flash` | `glm-5.4` |

The advised arm is worth keeping if it solves most of what the frontier arm solves at a clearly lower cost per solved task. On Anthropic models the rough target is 9/12 or better under $0.40 per solved, against Sonnet alone at $0.53.

## 8. Open Questions

* **Pricing and caching on Z.ai.** The adapter has no GLM prices, and a smoke test reported no cache reads. If Z.ai does not cache, the brief's ordering buys nothing there and the executor's context cost is higher than on Anthropic.
* **Who decides to consult.** The design lets the executor call `advise` and has the harness prompt it when stuck. Whether a cheap model consults at the right moments unprompted is something to measure, not assume.
* **Whether the advice must be pinned forever.** A second consult supersedes the first; only the newest should stay pinned.

## 9. Status

Built:

* **The tool and its seam.** `advise` (`crates/tools/src/advise.rs`, schema in `crates/tools/tools/advise.json`) and `AdviceRunner`, offered through `Builtin::with_advisor` only when a runner exists. The runner (`crates/cli/src/advisor.rs`) makes one `Provider::turn` with no tools, at effort `medium` unless the config entry names another, with a 32K `max_tokens` ceiling for thinking headroom. Its instructions are `crates/cli/prompts/advisor.md`.
* **The brief, sections 2, 4, 6 and 7.** The engine (`crates/engine/src/engine/advice.rs`) writes `brief` and `files` into the call's arguments before the `ToolCall` is journaled, so the journal holds what the tool received. The order is the task, the active plan, one line per tool call with its arguments cut to 160 bytes, then the last failing check with its last 50 lines. A failing check is an `Err`, a denial, a timeout, or a `shell` or `shell_output` result whose trailer reports a non-zero exit. The tool then adds section 3, the skeletons of up to 8 files the session read or edited, newest first, capped at 24 KB, and the question last.
* **Pinning.** The newest `Ok` advice is skipped by stale-output clearing and carried through compaction in a `<pinned_advice>` block, the way the plan is. A newer consult replaces it, and `/rewind` clears it.
* **The stuck trigger, in part.** After six model rounds in a row that each end with a failing check, the engine journals a user message telling the model to call `advise`, at most twice a turn, and only when the tool is offered.
* **Config and flag.** An `advisor` entry in `~/.summer/config.json` (`provider`, optional `model` and `effort`; a project file may not set it) and `--advisor <provider>/<model>`, which overrides it. A bad flag refuses to start; a stale entry warns and offers no tool.
* **Accounting.** Each consult's usage is added to the session's spend and journaled as an `advised` record carrying `call`, `provider`, `model` and `usage`. The Harbor adapter takes `--ak advisor=<provider>/<model>`, adds advisor tokens to the trial's totals, and reports `executor_cost_usd` and `advisor_cost_usd` in its metadata.

Deferred:

* **Section 3 item 5, the current diff.** The brief carries no diff from the snapshots yet.
* **Full text for a file named in the question.** Every file gets its skeleton only.
* **Section 5's other bounds.** Earlier compaction for a cheap executor, the "same edit failing twice" and spend-threshold triggers, and stopping the session after two consults are not built; the nudge does not stop anything.
* **A separate brief digest and size on the journal.** The brief is in the `ToolCall` arguments in full, so neither is recorded apart.
* **Pinning across a resume.** Like the active plan, the pinned advice is engine state, so a resumed session starts with none until its next consult; a compaction summary recorded before the resume still carries it.
* **A second provider's key in Harbor.** The adapter forwards the key of the executor's provider only, so an advisor on another provider needs its key passed to the container by hand.
