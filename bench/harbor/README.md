# Public benchmarks through Harbor

[Harbor](https://docs.harborframework.com/) runs agents on public benchmarks: it starts each task's container, runs the agent on the task's instruction, then grades what the agent left behind. `summer_agent.py` is summer's adapter. It copies a static `summer` into the container and runs one headless turn (`--print --mode full`).

`crates/bench` is summer's own fast regression suite; this directory is for comparing summer with other agents on shared tasks.

## Setup

You need Docker, [uv](https://docs.astral.sh/uv/), and an Anthropic API key.

```bash
uv tool install harbor
export ANTHROPIC_API_KEY=sk-ant-...
```

## Run

```bash
make harbor TASKS=5                     # five Terminal-Bench 2.1 tasks, to check the setup
make harbor                             # all 89 Terminal-Bench 2.1 tasks
make harbor DATASET=swe-bench/swe-bench-verified TASKS=50
make harbor DATASET=aider/aider-polyglot
make harbor MODEL=anthropic/claude-sonnet-5-5
```

Any OpenAI-compatible server (vLLM, SGLang, a neocloud) runs through summer's `local` provider. Name the model as `openai/<model>`, give the endpoint as `base_url`, and put the server's key in `OPENAI_API_KEY`:

```bash
OPENAI_API_KEY=... make harbor MODEL=openai/glm-5.3 \
  HARBOR_ARGS="--ak base_url=https://api.z.ai/api/coding/paas/v4/"
```

With a `base_url` the key goes only to that endpoint. Without one, `openai/...` means OpenAI itself.

`make harbor` builds the static binary first (`scripts/build-static.sh`, in Docker), then runs Harbor. Results go to `bench/harbor/jobs/<job>/`: `result.json` holds the mean reward, and each trial's `agent/` folder holds summer's answer (`summer.json`), its stderr, and its session journals. `harbor view bench/harbor/jobs` browses them.

| Variable | Default | Meaning |
| --- | --- | --- |
| `DATASET` | `terminal-bench/terminal-bench-2-1` | Any Harbor dataset (`harbor datasets list`) |
| `MODEL` | `anthropic/claude-opus-5-5` | `provider/model`, as summer's `--provider` and `--model` |
| `TASKS` | all | How many tasks to run |
| `JOBS` | `4` | How many trials at once |
| `HARBOR_ARGS` | none | More `harbor run` flags, such as `-k 3` for three attempts per task |

The adapter takes options through `HARBOR_ARGS="--ak name=value"`:

| Option | Default | Meaning |
| --- | --- | --- |
| `max_turns` | `200` | Model round-trips the turn may take |
| `max_tool_calls` | `100` | Tool calls one round-trip may make |
| `time_limit` | task timeout minus `60`s | Wall-clock seconds one turn may take; defaults to `[agent] timeout_sec` from `task.toml` minus 60 seconds, or no limit if missing |
| `effort` | unset | Reasoning effort, `low` to `max`; unset leaves the model's own default |
| `advisor` | unset | `provider/model` for the `advise` tool, such as `zai/glm-5.4`. Its tokens are journaled as `advised` records and priced apart: `cost_usd` is the sum, and the trial's metadata splits `executor_cost_usd` from `advisor_cost_usd`. The advisor's key must reach the container, which the adapter does only for the executor's provider |
| `show_thinking` | `false` | Record summarized thinking text in the session journals, so a run's reasoning can be read afterwards |
| `root` | the task's working directory | Where summer runs; its file tools reach nothing outside it, so try `--ak root=/` for tasks that edit system files |

## Eval

`make harbor` is one run. One run is not enough to decide anything: on these tasks a rerun differs by up to 1.8x in tokens and flips pass to fail. `make eval` runs one arm (a model, optionally an effort and an advisor) on a fixed task set, several attempts per task, and prints a report; `make eval-report` puts arms side by side.

```bash
make eval MODEL=anthropic/claude-sonnet-5-5
make eval MODEL=zai/glm-5.3-flash ADVISOR=zai/glm-5.4 SET=cheap20
make eval MODEL=anthropic/claude-sonnet-5-5 DRY_RUN=1   # print the checks and the command only
```

Task sets are files in `sets/`, one Terminal-Bench 2.1 task per line, `#` for comments: `heavy4` (four long tasks that separate arms on cost) and `cheap20` (twenty cheap ones, for a broad pass rate).

| Variable | Default | Meaning |
| --- | --- | --- |
| `MODEL` | required | `provider/model` the arm runs |
| `SET` | `heavy4` | A set name in `sets/`, or a path to a set file |
| `ATTEMPTS` | `3` | Runs of every task |
| `JOBS` | `2` for `zai/*`, `4` otherwise | Trials at once |
| `EFFORT` | unset | The adapter's `effort` |
| `ADVISOR` | unset | The adapter's `advisor`, on the same provider as `MODEL` |
| `NAME` | from set, model, effort, advisor | The job's directory under `jobs/` |
| `BINARY` | the static build | The summer to install; given, `make eval` skips `make static` |
| `HARBOR_ARGS` | none | More `harbor run` flags |
| `RESUME` | unset | `1` finishes an existing job with `harbor job resume` |
| `NETWORK_BUDGET` | `28` | Docker bridge networks allowed in use at once |

A key missing from the environment (`ANTHROPIC_API_KEY`, `ZAI_API_KEY`) is read from the keychain entry `/login` writes: service `summer-code`, account `anthropic` or `zai`. Before anything starts, `scripts/eval.sh` guards against the failures earlier runs hit:

- **Stale networks.** Every trial gets a Docker network, and runs that were killed leave theirs behind; with four jobs at once, Docker ran out of address pools and every trial in two jobs failed at setup. The script removes `*__env_default` networks that have no containers, then refuses to start if the networks in use plus `JOBS` would pass `NETWORK_BUDGET` (Docker's default pools hold about 31).
- **Rate limits.** Z.ai limits concurrent sessions per key: six at once lost 10 of 12 trials. Hence `JOBS=2` for `zai/*`.
- **Mixed results.** A `NAME` that already exists under `jobs/` is refused, so two arms never share a directory; `RESUME=1` resumes it from its own `config.json` instead.
- **A cross-provider advisor.** The adapter forwards only the executor's key, so an advisor on another provider would never be offered; the script refuses the arm.

The report counts each finished trial once, by its first matching class: **solved** (reward 1, even after a timeout), **rate limited** or **truncated** (summer's error text says so), **provider** (summer's error text starts with `transport:`, `server:` or `overloaded:`: the provider could not answer once retries were spent), **timeout** (`AgentTimeoutError`), **infra** (any other exception, such as a `docker compose` failure), else **failed**. Every pass rate carries its Wilson 95% interval, which at twelve trials is wide: 12/12 is 76-100%. Cost is `n/a` when any trial has no price, since a partial sum would flatter the arm. Claude Code jobs report the same way, without the three classes that read summer's answer.

Compare arms by job name, or point `JOBS_DIR` at another checkout's jobs:

```bash
make eval MODEL=anthropic/claude-sonnet-5-5 NAME=sonnet-a
make eval MODEL=anthropic/claude-haiku-4-5 NAME=haiku-a
make eval-report JOBS_LIST="sonnet-a haiku-a"
python3 bench/harbor/report.py --jobs-dir ../other/bench/harbor/jobs sonnet-a haiku-a
```

The report prints an arms table, an outcomes table (solved, pass rate, interval, and each failure class), a cost table (mean output tokens, total cost, cost per solve, advisor cost), and a per-task table of solved/attempts for every arm. `uvx pytest bench/harbor/test_report.py` tests the classification and the interval.

## Cost

Every trial is a full agent run against the API. Start with `TASKS=5` and read `result.json` and the cost in `harbor view` before running a whole dataset. Compare harnesses on the same model: run Harbor's own `claude-code` agent (`-a claude-code`) with the same `-m` for the baseline.
