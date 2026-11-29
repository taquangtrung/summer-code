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
| `effort` | unset | Reasoning effort, `low` to `max`; unset leaves the model's own default |
| `advisor` | unset | `provider/model` for the `advise` tool, such as `zai/glm-5.4`. Its tokens are journaled as `advised` records and priced apart: `cost_usd` is the sum, and the trial's metadata splits `executor_cost_usd` from `advisor_cost_usd`. The advisor's key must reach the container, which the adapter does only for the executor's provider |
| `show_thinking` | `false` | Record summarized thinking text in the session journals, so a run's reasoning can be read afterwards |
| `root` | the task's working directory | Where summer runs; its file tools reach nothing outside it, so try `--ak root=/` for tasks that edit system files |

## Cost

Every trial is a full agent run against the API. Start with `TASKS=5` and read `result.json` and the cost in `harbor view` before running a whole dataset. Compare harnesses on the same model: run Harbor's own `claude-code` agent (`-a claude-code`) with the same `-m` for the baseline.
