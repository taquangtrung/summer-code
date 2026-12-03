"""Summer as a Harbor agent, for Terminal-Bench, SWE-bench Verified, and the
other datasets Harbor runs.

Harbor starts each task's container, and this adapter copies a static
``summer`` into it and runs one headless turn on the task's instruction. The
verifier then grades whatever the turn left behind. See README.md beside this
file for how to build the binary and run a dataset.
"""

import json
import shlex
import tempfile
import tomllib
from collections.abc import Iterator
from pathlib import Path
from typing import Annotated, override

from harbor.agents.agent_auth_resolution import ModelConnectionSpec
from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template
from harbor.agents.options import Cli, InstalledAgentOptions
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext
from harbor.models.model_api_format import ModelApiFormat
from harbor.models.trial.paths import EnvironmentPaths
from pydantic import Field

# ========================================================================
# Constants
# ========================================================================

#: The static build ``scripts/build-static.sh`` produces, from this repository.
DEFAULT_BINARY = (
    Path(__file__).resolve().parents[2]
    / "target/static/x86_64-unknown-linux-musl/release/summer"
)

#: Where the binary goes in the task container.
REMOTE_BINARY = "/usr/local/bin/summer"

#: What the container gets besides summer, matching what Harbor's own
#: ``claude-code`` agent installs before it runs. Terminal-Bench graders fetch
#: their tooling with ``curl``; a container where the agent left none makes
#: grading download it, and on a flaky network that failed summer's trials
#: and not Claude Code's for no reason either agent caused.
SYSTEM_DEPENDENCIES = ("curl",)

#: The provider a model name without one is taken to mean.
DEFAULT_PROVIDER = "anthropic"

#: Summer's provider for any OpenAI-compatible server (vLLM, SGLang, a
#: neocloud), and the variables it reads its endpoint and key from.
LOCAL_PROVIDER = "local"
LOCAL_BASE_URL_ENV = "SUMMER_LOCAL_BASE_URL"
LOCAL_API_KEY_ENV = "SUMMER_LOCAL_API_KEY"

#: The headless answer, the session journals, and stderr, under the agent's
#: log directory, which Harbor copies back to the host after the run.
RESULT_FILE = "summer.json"
STDERR_FILE = "summer.stderr"
SESSIONS_DIR = "sessions"

#: The task text, uploaded beside the logs and fed to summer on stdin rather
#: than passed as an argument. On the command line it is in the `cmdline` of
#: summer and of the shell that starts it, and a task that has the model clean
#: up processes by name matches both: on `make-mips-interpreter` the model
#: killed every process whose command line mentioned `vm.js`, the task's own
#: emulator, and so killed summer mid-call with no result written.
INSTRUCTION_FILE = "instruction.md"

#: The task metadata file Harbor puts beside the environment directory, and
#: the margin subtracted from its ``[agent] timeout_sec`` so summer stops and
#: writes its result before Harbor kills the container.
TASK_TOML = "task.toml"
TIME_LIMIT_MARGIN_SEC = 60

#: The journal record a model round writes, and the token counts it carries.
MODEL_TURN = "model_turn"
#: The journal record an ``advise`` call writes for the advisor's one turn. It
#: names the advisor's provider and model, which a ``model_turn`` does not need
#: to: the executor's are the run's own.
ADVISED = "advised"
USAGE_FIELDS = ("input", "output", "cache_read", "cache_write")

#: First-party prices in USD per million tokens, per provider and journal usage
#: field, so a run reports what it cost the way Harbor's claude-code agent does.
#: Anthropic cache writes are the 5-minute rate (1.25x input), the TTL summer
#: requests. Z.ai lists no cache-write price (storage is free for now), so a
#: write is charged as input. A model missing here reports no cost rather than
#: a wrong one.
PRICES_PER_MTOK = {
    ("anthropic", "claude-opus-5-5"): {
        "input": 4.0,
        "output": 20.0,
        "cache_write": 5.0,
        "cache_read": 0.20,
    },
    ("anthropic", "claude-sonnet-5-5"): {
        "input": 2.0,
        "output": 10.0,
        "cache_write": 2.5,
        "cache_read": 0.20,
    },
    ("anthropic", "claude-haiku-4-5"): {
        "input": 1.0,
        "output": 5.0,
        "cache_write": 1.25,
        "cache_read": 0.10,
    },
    ("zai", "glm-5.4"): {
        "input": 1.40,
        "output": 4.40,
        "cache_write": 1.40,
        "cache_read": 0.26,
    },
    ("zai", "glm-5.3"): {
        "input": 1.40,
        "output": 4.40,
        "cache_write": 1.40,
        "cache_read": 0.26,
    },
    ("zai", "glm-5.3-flash"): {
        "input": 0.15,
        "output": 0.50,
        "cache_write": 0.15,
        "cache_read": 0.03,
    },
}
TOKENS_PER_MTOK = 1_000_000


# ========================================================================
# Options
# ========================================================================


class SummerOptions(InstalledAgentOptions):
    """What ``--ak name=value`` may set for a run."""

    binary: str = Field(
        default=str(DEFAULT_BINARY),
        description="Host path of the static summer binary to install.",
    )
    root: str | None = Field(
        default=None,
        description=(
            "Directory to run summer in, which bounds what its file tools reach. "
            "Defaults to the task's working directory; `/` for tasks that edit "
            "system files."
        ),
    )
    max_turns: Annotated[int, Cli("--max-turns")] = Field(
        default=200, description="Model round-trips the turn may take."
    )
    max_tool_calls: Annotated[int, Cli("--max-tool-calls")] = Field(
        default=100, description="Tool calls one round-trip may make."
    )
    time_limit: Annotated[int | None, Cli("--time-limit")] = Field(
        default=None,
        description=(
            "Wall-clock seconds the turn may take. Unset defaults to the "
            "task's [agent] timeout_sec minus 60 seconds, when task.toml has one."
        ),
    )
    effort: Annotated[str | None, Cli("--effort")] = Field(
        default=None,
        description="Reasoning effort, low to max. Unset sends none: the model's own default.",
    )
    advisor: Annotated[str | None, Cli("--advisor")] = Field(
        default=None,
        description=(
            "The model the `advise` tool consults, as provider/model. Its key must "
            "reach the container, which the adapter does for the executor's provider."
        ),
    )
    show_thinking: Annotated[bool, Cli("--show-thinking")] = Field(
        default=False,
        description="Record summarized thinking text in the journals, to read what a run reasoned about.",
    )


# ========================================================================
# Agent
# ========================================================================


class Summer(BaseInstalledAgent):
    """Runs the summer coding agent headlessly in the task container."""

    # A model given `--ak base_url=...` runs on summer's local provider, which
    # takes any OpenAI-compatible endpoint; see `_connection`.
    capabilities = AgentCapabilities(base_url=True)
    # Harbor reads Z.ai's key from ZAI_API_KEY; summer's zai profile reads its
    # own variable.
    MODEL_CONNECTION = ModelConnectionSpec(
        default_provider=DEFAULT_PROVIDER,
        supported_api_formats=[
            ModelApiFormat.ANTHROPIC_MESSAGES,
            ModelApiFormat.OPENAI_CHAT_COMPLETIONS,
        ],
        api_key_destination_names={
            "anthropic": "ANTHROPIC_API_KEY",
            "zai": "SUMMER_ZAI_API_KEY",
        },
    )

    options_model = SummerOptions

    @staticmethod
    @override
    def name() -> str:
        return "summer"

    @override
    def get_version_command(self) -> str | None:
        return f"{REMOTE_BINARY} --version"

    @override
    def parse_version(self, stdout: str) -> str:
        return stdout.strip().removeprefix("summer").strip()

    @override
    async def install(self, environment: BaseEnvironment) -> None:
        binary = Path(self.options.binary)
        if not binary.is_file():
            raise FileNotFoundError(
                f"no summer binary at {binary}; run scripts/build-static.sh first"
            )
        await self.ensure_system_dependencies(environment, SYSTEM_DEPENDENCIES)
        await environment.upload_file(binary, REMOTE_BINARY)
        await self.exec_as_root(
            environment,
            command=f"chmod 755 {REMOTE_BINARY} && {REMOTE_BINARY} --version",
        )

    @override
    @with_prompt_template
    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        provider, model, env = self._connection()
        logs = EnvironmentPaths.agent_dir
        enter_root = (
            f"cd {shlex.quote(self.options.root)} && " if self.options.root else ""
        )
        # `--mode full` because nobody is there to answer a prompt: in a headless
        # run an unanswered prompt is a denial, and the task's container is
        # throwaway by design. The exit status is kept in the result file rather
        # than returned, so a turn that stopped on a limit is still graded.
        # The session store is linked into the log directory rather than copied
        # there afterwards: Harbor kills a run at its timeout, and a copy that
        # never ran lost the journals of exactly the runs worth reading.
        sessions = logs / SESSIONS_DIR
        prompt = logs / INSTRUCTION_FILE
        with tempfile.TemporaryDirectory() as scratch:
            staged = Path(scratch) / INSTRUCTION_FILE
            staged.write_text(instruction)
            await environment.upload_file(staged, str(prompt))
        command = (
            f'mkdir -p {sessions} "$HOME/.summer" && '
            f'ln -sfn {sessions} "$HOME/.summer/projects" && {enter_root}'
            f"{REMOTE_BINARY} --print < {prompt} "
            f"--output-format json --mode full "
            f"--provider {shlex.quote(provider)} --model {shlex.quote(model)} "
            f"{self._cli_flags(environment)} "
            f"> {logs / RESULT_FILE} 2> {logs / STDERR_FILE}; true"
        )
        await self.exec_as_agent(environment, command=command, env=env)

    @override
    def populate_context_post_run(self, context: AgentContext) -> None:
        executor = self._journal_usage()
        advisors = self._advisor_usage()
        usage = dict(executor)
        for advised in advisors.values():
            for field in USAGE_FIELDS:
                usage[field] += advised[field]
        # Harbor's claude-code agent counts every prompt token as input and
        # only cache reads as cached; the journal's ``input`` is the uncached
        # remainder alone, so it is summed back up to compare like with like.
        context.n_input_tokens = (
            usage["input"] + usage["cache_read"] + usage["cache_write"]
        )
        context.n_cache_tokens = usage["cache_read"]
        context.n_output_tokens = usage["output"]
        executor_cost = _cost(self._provider_and_model(), executor)
        advisor_cost = _advisor_cost(advisors)
        context.cost_usd = (
            None
            if executor_cost is None or advisor_cost is None
            else executor_cost + advisor_cost
        )
        metadata: dict = {}
        if advisors:
            # Per role, since the experiment is whether the cheap executor plus
            # the advisor costs less per solve than the advisor's model alone.
            metadata["executor_cost_usd"] = executor_cost
            metadata["advisor_cost_usd"] = advisor_cost
            metadata["advisor_usage"] = {
                f"{provider}/{model}": advised
                for (provider, model), advised in advisors.items()
            }
        result = self._result()
        if result is not None:
            metadata |= {
                "stop": result.get("stop"),
                "tool_calls": result.get("tool_calls"),
                "is_error": result.get("is_error"),
            }
        if metadata:
            context.metadata = metadata

    def _cli_flags(self, environment: BaseEnvironment) -> str:
        """CLI flags for ``summer``, filling ``--time-limit`` from the task when unset."""
        flags = self.build_cli_flags()
        if self.options.time_limit is None:
            budget = _task_time_limit(environment)
            if budget is not None:
                flags = f"{flags} --time-limit {budget}".strip()
        return flags

    def _connection(self) -> tuple[str, str, dict[str, str]]:
        """Summer's provider and model, and the environment carrying its key.

        With a base URL the run goes to summer's local provider at exactly that
        endpoint, and nowhere else: under the provider's own name summer would
        send the key to that vendor's endpoint instead, which is how a GLM key
        once reached api.openai.com.
        """
        provider, model = self._provider_and_model()
        connection = self.model_connection
        base_url = connection.user_supplied_base_url
        if not base_url:
            return provider, model, dict(connection.env)
        if not connection.api_key:
            raise ValueError(f"a key for {base_url} is needed, as {provider}'s key")
        env = {LOCAL_BASE_URL_ENV: base_url, LOCAL_API_KEY_ENV: connection.api_key}
        return LOCAL_PROVIDER, model, env

    def _provider_and_model(self) -> tuple[str, str]:
        """The ``provider/model`` Harbor was given, as summer's two flags."""
        if not self.model_name:
            raise ValueError(
                "pass a model with -m, such as anthropic/claude-sonnet-5-5"
            )
        provider, _, model = self.model_name.rpartition("/")
        return provider or DEFAULT_PROVIDER, model

    def _journal_usage(self) -> dict[str, int]:
        """Every executor round's usage, summed over the session journals.

        The journals rather than the result file, because a run stopped at the
        timeout writes no result, and its journals still say what it spent.
        """
        totals = dict.fromkeys(USAGE_FIELDS, 0)
        for record in self._journal_records(MODEL_TURN):
            _add_usage(totals, record)
        return totals

    def _advisor_usage(self) -> dict[tuple[str, str], dict[str, int]]:
        """Every advisor consult's usage, summed per (provider, model)."""
        totals: dict[tuple[str, str], dict[str, int]] = {}
        for record in self._journal_records(ADVISED):
            key = (record.get("provider", ""), record.get("model", ""))
            _add_usage(totals.setdefault(key, dict.fromkeys(USAGE_FIELDS, 0)), record)
        return totals

    def _journal_records(self, kind: str) -> Iterator[dict]:
        """Every journal record of ``kind``, across the session journals."""
        for journal in (self.logs_dir / SESSIONS_DIR).rglob("*.jsonl"):
            for line in journal.read_text().splitlines():
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    # The last line of a run killed mid-write.
                    continue
                if record.get("kind") == kind:
                    yield record

    def _result(self) -> dict | None:
        """The headless answer's last line, or ``None`` if the turn wrote none."""
        path = self.logs_dir / RESULT_FILE
        if not path.is_file():
            return None
        lines = [line for line in path.read_text().splitlines() if line.strip()]
        if not lines:
            return None
        try:
            return json.loads(lines[-1])
        except json.JSONDecodeError:
            return None


# ========================================================================
# Functions
# ========================================================================


def _task_time_limit(environment: BaseEnvironment) -> int | None:
    """Wall-clock budget from the task's ``task.toml`` minus a safety margin.

    Returns ``None`` when the file, ``[agent]`` section, or ``timeout_sec`` is
    missing, or when the timeout is no longer than ``TIME_LIMIT_MARGIN_SEC``.
    """
    env_dir = getattr(environment, "environment_dir", None)
    if env_dir is None:
        return None
    path = Path(env_dir).parent / TASK_TOML
    if not path.is_file():
        return None
    try:
        data = tomllib.loads(path.read_text())
    except (OSError, tomllib.TOMLDecodeError):
        return None
    agent = data.get("agent")
    if not isinstance(agent, dict):
        return None
    timeout = agent.get("timeout_sec")
    if isinstance(timeout, bool) or not isinstance(timeout, int | float):
        return None
    budget = int(timeout) - TIME_LIMIT_MARGIN_SEC
    return budget if budget > 0 else None


def _add_usage(totals: dict[str, int], record: dict) -> None:
    """Add a journal record's ``usage`` to ``totals``, field by field."""
    usage = record.get("usage", {})
    for field in USAGE_FIELDS:
        totals[field] += usage.get(field, 0)


def _cost(provider_and_model: tuple[str, str], usage: dict[str, int]) -> float | None:
    """What ``usage`` cost at first-party prices, or ``None`` for a model or
    provider with no entry in ``PRICES_PER_MTOK``."""
    prices = PRICES_PER_MTOK.get(provider_and_model)
    if prices is None:
        return None
    return sum(usage[field] * prices[field] for field in USAGE_FIELDS) / TOKENS_PER_MTOK


def _advisor_cost(advisors: dict[tuple[str, str], dict[str, int]]) -> float | None:
    """What every advisor consult cost, or ``None`` if any advisor has no
    price: a partial sum would report a cheaper run than the one that ran."""
    total = 0.0
    for provider_and_model, usage in advisors.items():
        cost = _cost(provider_and_model, usage)
        if cost is None:
            return None
        total += cost
    return total
