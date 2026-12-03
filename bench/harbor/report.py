"""Side-by-side report over Harbor jobs, one row per job, so arms of an eval
can be compared on the same footing.

Run-to-run variance on Terminal-Bench is large (pass/fail flips, up to 1.8x in
tokens), so a pass rate means little without its sample size: every rate is
printed with its Wilson 95% interval. Failures are split by cause, because a
trial lost to a rate limit or a Docker setup error says nothing about the
agent. Pure stdlib, so it runs anywhere ``python3`` does:

    python3 bench/harbor/report.py JOB [JOB ...] [--jobs-dir DIR]
"""

import argparse
import json
import math
import sys
from dataclasses import dataclass, field
from pathlib import Path

# ========================================================================
# Constants
# ========================================================================

#: Where ``make eval`` and ``make harbor`` write jobs, in this repository.
DEFAULT_JOBS_DIR = Path(__file__).resolve().parent / "jobs"

#: The verifier reward a solved trial earns. Terminal-Bench grades 0 or 1.
SOLVED_REWARD = 1.0

#: Harbor's exception type for a run killed at the task's agent timeout. Any
#: other exception is an error in setting up or running the trial.
TIMEOUT_EXCEPTION = "AgentTimeoutError"

#: Summer's headless answer, under the trial's agent log directory. Claude
#: Code trials have none, which only means they are never rate limited or
#: truncated by this report's reading.
SUMMER_RESULT = Path("agent") / "summer.json"

#: What summer's error text says when a turn ended on a provider rate limit or
#: an output cut off at ``max_tokens``.
RATE_LIMITED_MARK = "rate limited"
TRUNCATED_MARK = "truncated"

#: How summer's error text starts when a turn ended because the provider could
#: not answer once its retries were spent: a dropped or cut connection, or a
#: server error. Prefixes, since the text is the error's kind and then its
#: message, and a message can name anything.
PROVIDER_FAILURE_PREFIXES = ("transport:", "server:", "overloaded:")

#: The outcome classes, in the order the report prints them. A trial is
#: ``solved`` on its reward alone, whatever else went wrong around it.
SOLVED = "solved"
FAILED = "failed"
TIMEOUT = "timeout"
RATE_LIMITED = "rate limited"
TRUNCATED = "truncated"
PROVIDER = "provider"
INFRA = "infra"
FAILURE_CLASSES = (FAILED, TIMEOUT, RATE_LIMITED, TRUNCATED, PROVIDER, INFRA)

#: The normal quantile for a two-sided 95% interval.
WILSON_Z = 1.96

#: What a cell shows when its value is unknown, and when it does not apply.
UNKNOWN = "n/a"
ABSENT = "-"


# ========================================================================
# Data Structures
# ========================================================================


@dataclass
class Trial:
    """One finished trial, reduced to what the report counts."""

    task: str
    outcome: str
    output_tokens: int | None
    cost_usd: float | None
    #: ``None`` when the trial ran no advisor; ``UNKNOWN`` when it ran one the
    #: adapter could not price.
    advisor_cost_usd: float | str | None


@dataclass
class Job:
    """One Harbor job: the arm it ran and the trials it has finished."""

    name: str
    agent: str
    model: str
    effort: str
    advisor: str
    trials: list[Trial] = field(default_factory=list)
    running: int = 0

    def count(self, outcome: str) -> int:
        return sum(trial.outcome == outcome for trial in self.trials)


# ========================================================================
# Main
# ========================================================================


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("jobs", nargs="+", help="job names or job directories")
    parser.add_argument(
        "--jobs-dir",
        type=Path,
        default=DEFAULT_JOBS_DIR,
        help="where job names are looked up (default: %(default)s)",
    )
    args = parser.parse_args(argv)
    try:
        jobs = [load_job(resolve_job(name, args.jobs_dir)) for name in args.jobs]
    except (FileNotFoundError, json.JSONDecodeError, KeyError) as error:
        print(f"report: {error}", file=sys.stderr)
        return 1
    print(render_report(jobs))
    return 0


# ========================================================================
# Loading
# ========================================================================


def resolve_job(name: str, jobs_dir: Path) -> Path:
    """A job directory given as a path, or by name under ``jobs_dir``."""
    for candidate in (Path(name), jobs_dir / name):
        if (candidate / "config.json").is_file():
            return candidate
    raise FileNotFoundError(f"no job {name!r} (looked in {jobs_dir})")


def load_job(path: Path) -> Job:
    """Read a job's arm from its ``config.json`` and every trial under it."""
    config = json.loads((path / "config.json").read_text())
    agent = config["agents"][0]
    kwargs = agent.get("kwargs") or {}
    job = Job(
        name=path.name,
        agent=agent["name"].rpartition(":")[2].lower(),
        model=agent.get("model_name") or ABSENT,
        effort=kwargs.get("effort") or ABSENT,
        advisor=kwargs.get("advisor") or ABSENT,
    )
    for result_path in sorted(path.glob("*/result.json")):
        result = json.loads(result_path.read_text())
        if not result.get("finished_at"):
            job.running += 1
            continue
        job.trials.append(read_trial(result, summer_result(result_path.parent)))
    return job


def summer_result(trial_dir: Path) -> dict | None:
    """Summer's headless answer (its last JSON line), or ``None`` for a trial
    that wrote none: Claude Code, or a summer run killed at the timeout."""
    path = trial_dir / SUMMER_RESULT
    if not path.is_file():
        return None
    lines = [line for line in path.read_text().splitlines() if line.strip()]
    try:
        return json.loads(lines[-1]) if lines else None
    except json.JSONDecodeError:
        return None


def read_trial(result: dict, summer: dict | None) -> Trial:
    """Reduce a trial's ``result.json`` (and summer's answer) to a ``Trial``."""
    agent_result = result.get("agent_result") or {}
    metadata = agent_result.get("metadata") or {}
    advisor_cost = None
    if "advisor_cost_usd" in metadata:
        advisor_cost = metadata["advisor_cost_usd"]
        if advisor_cost is None:
            advisor_cost = UNKNOWN
    return Trial(
        task=result["task_name"].rpartition("/")[2],
        outcome=classify(result, summer),
        output_tokens=agent_result.get("n_output_tokens"),
        cost_usd=agent_result.get("cost_usd"),
        advisor_cost_usd=advisor_cost,
    )


# ========================================================================
# Classification
# ========================================================================


def classify(result: dict, summer: dict | None) -> str:
    """Which outcome class a finished trial falls in.

    The reward decides ``solved`` first: Harbor grades a trial even after its
    agent timed out, and a pass is a pass. Summer's error text is read only
    when the turn itself reported an error, since a task's own subject (such
    as ``sqlite-db-truncate``) can put either mark in an ordinary answer.
    """
    rewards = (result.get("verifier_result") or {}).get("rewards") or {}
    reward = rewards.get("reward")
    if reward is not None and reward >= SOLVED_REWARD:
        return SOLVED
    if summer is not None and summer.get("is_error"):
        text = str(summer.get("result", ""))
        if RATE_LIMITED_MARK in text:
            return RATE_LIMITED
        if TRUNCATED_MARK in text:
            return TRUNCATED
        if text.startswith(PROVIDER_FAILURE_PREFIXES):
            return PROVIDER
    exception = (result.get("exception_info") or {}).get("exception_type")
    if exception == TIMEOUT_EXCEPTION:
        return TIMEOUT
    if exception:
        return INFRA
    return FAILED


def wilson_interval(successes: int, n: int, z: float = WILSON_Z) -> tuple[float, float]:
    """The Wilson score interval for ``successes`` out of ``n``.

    Wilson rather than the normal approximation because the samples here are a
    dozen trials, where ``p +/- z*sqrt(p(1-p)/n)`` collapses to zero width at
    0/12 and 12/12 and claims a certainty twelve trials cannot give.
    """
    if n == 0:
        return 0.0, 1.0
    p = successes / n
    denominator = 1 + z * z / n
    centre = (p + z * z / (2 * n)) / denominator
    spread = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / denominator
    return max(0.0, centre - spread), min(1.0, centre + spread)


# ========================================================================
# Rendering
# ========================================================================


def render_report(jobs: list[Job]) -> str:
    """The arms, outcome, cost, and per-task tables, one after another.

    Several narrow tables rather than one wide one, so each fits a terminal;
    every table has one row per job in the same order.
    """
    arms = [
        [str(index), job.name, job.agent, job.model, job.effort, job.advisor]
        for index, job in enumerate(jobs, start=1)
    ]
    outcomes = [[job.name, *outcome_cells(job)] for job in jobs]
    costs = [[job.name, *cost_cells(job)] for job in jobs]
    arm_headers = ["#", "job", "agent", "model", "effort", "advisor"]
    outcome_headers = ["job", "solved", "pass", "95% CI"]
    outcome_headers += ["fail", "timeout", "ratelim", "trunc", "provider", "infra"]
    cost_headers = ["job", "out tok/trial", "cost", "$/solved", "advisor $"]
    task_headers, task_rows = task_table(jobs)
    sections = [
        f"Arms\n{render_table(arm_headers, arms, left=len(arm_headers))}",
        f"Outcomes\n{render_table(outcome_headers, outcomes)}",
        f"Cost\n{render_table(cost_headers, costs)}",
        "Per task (solved/attempts; columns are the arms' #)\n"
        + render_table(task_headers, task_rows),
    ]
    running = [f"{job.name}: {job.running}" for job in jobs if job.running]
    if running:
        sections.append("Still running, not counted above: " + ", ".join(running))
    return "\n\n".join(sections)


def outcome_cells(job: Job) -> list[str]:
    n = len(job.trials)
    solved = job.count(SOLVED)
    if n:
        low, high = wilson_interval(solved, n)
        rate, interval = f"{solved / n:.0%}", f"{low * 100:.0f}-{high:.0%}"
    else:
        rate = interval = ABSENT
    failures = [str(job.count(outcome)) for outcome in FAILURE_CLASSES]
    return [f"{solved}/{n}", rate, interval, *failures]


def cost_cells(job: Job) -> list[str]:
    tokens = [t.output_tokens for t in job.trials if t.output_tokens is not None]
    mean_tokens = f"{sum(tokens) / len(tokens):,.0f}" if tokens else UNKNOWN
    costs = [trial.cost_usd for trial in job.trials]
    total = None if not costs or None in costs else sum(costs)
    solved = job.count(SOLVED)
    return [
        mean_tokens,
        UNKNOWN if total is None else f"${total:.2f}",
        UNKNOWN if total is None or not solved else f"${total / solved:.2f}",
        advisor_cost_cell(job),
    ]


def advisor_cost_cell(job: Job) -> str:
    """Advisor spend summed, ``-`` if no trial consulted one, ``n/a`` if any
    consult was unpriced: a partial sum would undercount the arm."""
    costs = [t.advisor_cost_usd for t in job.trials if t.advisor_cost_usd is not None]
    if not costs:
        return ABSENT
    if UNKNOWN in costs:
        return UNKNOWN
    return f"${sum(costs):.2f}"


def task_table(jobs: list[Job]) -> tuple[list[str], list[list[str]]]:
    tasks = sorted({trial.task for job in jobs for trial in job.trials})
    rows = []
    for task in tasks:
        row = [task]
        for job in jobs:
            ran = [trial for trial in job.trials if trial.task == task]
            solved = sum(trial.outcome == SOLVED for trial in ran)
            row.append(f"{solved}/{len(ran)}" if ran else ABSENT)
        rows.append(row)
    headers = ["task", *(str(index) for index in range(1, len(jobs) + 1))]
    return headers, rows


def render_table(headers: list[str], rows: list[list[str]], left: int = 1) -> str:
    """A plain-text table: the first ``left`` columns (the labels) aligned
    left, the rest (the numbers) right, so digits line up."""
    widths = [max(map(len, column)) for column in zip(headers, *rows, strict=True)]

    def line(cells: list[str]) -> str:
        padded = [
            cell.ljust(width) if index < left else cell.rjust(width)
            for index, (cell, width) in enumerate(zip(cells, widths, strict=True))
        ]
        return "  ".join(padded).rstrip()

    rule = "  ".join("-" * width for width in widths)
    return "\n".join([line(headers), rule, *map(line, rows)])


if __name__ == "__main__":
    sys.exit(main())
