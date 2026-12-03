"""Tests for report.py: the outcome classes and the Wilson interval, on small
fixture dicts shaped like Harbor's ``result.json`` and summer's answer.

    uvx pytest bench/harbor/test_report.py
"""

import json

import pytest
import report

# ========================================================================
# Fixtures
# ========================================================================


def trial_result(reward=None, exception=None, finished=True, cost=0.5, task="t"):
    """A ``result.json`` with only the fields the report reads."""
    return {
        "task_name": f"terminal-bench/{task}",
        "verifier_result": None if reward is None else {"rewards": {"reward": reward}},
        "exception_info": None if exception is None else {"exception_type": exception},
        "agent_result": {"n_output_tokens": 100, "cost_usd": cost},
        "finished_at": "2026-11-29T12:47:16Z" if finished else None,
    }


def summer_error(text):
    """Summer's headless answer for a turn that ended in an error."""
    return {"result": text, "stop": "failed", "is_error": True}


def write_job(path, results, kwargs=None):
    """A job directory holding ``config.json`` and one trial per result."""
    path.mkdir()
    config = {
        "agents": [
            {
                "name": "summer_agent:Summer",
                "model_name": "zai/glm-5.3-flash",
                "kwargs": kwargs or {},
            }
        ]
    }
    (path / "config.json").write_text(json.dumps(config))
    for index, result in enumerate(results):
        trial = path / f"trial__{index}"
        trial.mkdir()
        (trial / "result.json").write_text(json.dumps(result))
    return path


# ========================================================================
# Classification
# ========================================================================


@pytest.mark.parametrize(
    ("result", "summer", "expected"),
    [
        (trial_result(reward=1.0), None, report.SOLVED),
        # Harbor grades a run killed at the timeout; a pass still counts.
        (trial_result(reward=1.0, exception="AgentTimeoutError"), None, report.SOLVED),
        (trial_result(reward=0.0), None, report.FAILED),
        (trial_result(reward=0.0, exception="AgentTimeoutError"), None, report.TIMEOUT),
        (trial_result(exception="RuntimeError"), None, report.INFRA),
        (
            trial_result(reward=0.0),
            summer_error("rate limited (retry after None)"),
            report.RATE_LIMITED,
        ),
        (
            trial_result(reward=0.0),
            summer_error("model output was truncated: raise max_tokens"),
            report.TRUNCATED,
        ),
        # The provider could not answer once retries were spent, which says
        # nothing about the model's ability to do the task.
        (
            trial_result(reward=0.0),
            summer_error("transport: error sending request for url (https://api.z.ai)"),
            report.PROVIDER,
        ),
    ],
    ids=[
        "solved",
        "solved-after-timeout",
        "failed",
        "timeout",
        "infra",
        "rate",
        "trunc",
        "provider",
    ],
)
def test_classify_names_each_outcome(result, summer, expected):
    assert report.classify(result, summer) == expected


def test_classify_ignores_marks_in_an_answer_that_is_not_an_error():
    answer = {"result": "I truncated the table as asked.", "is_error": False}

    assert report.classify(trial_result(reward=0.0), answer) == report.FAILED


def test_classify_without_summer_answer_reads_only_harbor_fields():
    # A Claude Code trial: no summer.json at all.
    result = trial_result(exception="NonZeroAgentExitCodeError")

    assert report.classify(result, None) == report.INFRA


# ========================================================================
# Wilson interval
# ========================================================================


def test_wilson_interval_of_all_passes_still_has_width():
    low, high = report.wilson_interval(12, 12)

    assert (round(low, 3), high) == (0.757, 1.0)


def test_wilson_interval_of_no_passes_is_bounded_above_zero():
    low, high = report.wilson_interval(0, 12)

    assert (low, round(high, 3)) == (0.0, 0.243)


def test_wilson_interval_is_symmetric_at_half():
    low, high = report.wilson_interval(5, 10)

    assert low == pytest.approx(1 - high)


def test_wilson_interval_of_no_trials_is_uninformative():
    assert report.wilson_interval(0, 0) == (0.0, 1.0)


# ========================================================================
# Jobs
# ========================================================================


def test_load_job_counts_unfinished_trials_as_running(tmp_path):
    job = report.load_job(
        write_job(
            tmp_path / "j", [trial_result(reward=1.0), trial_result(finished=False)]
        )
    )

    assert (len(job.trials), job.running) == (1, 1)


def test_cost_is_unknown_when_any_trial_lacks_one(tmp_path):
    results = [trial_result(reward=1.0), trial_result(reward=1.0, cost=None)]
    job = report.load_job(write_job(tmp_path / "j", results))

    assert report.cost_cells(job)[1:3] == [report.UNKNOWN, report.UNKNOWN]


def test_cost_per_solved_divides_by_solved_trials_only(tmp_path):
    results = [trial_result(reward=1.0, cost=1.0), trial_result(reward=0.0, cost=3.0)]
    job = report.load_job(write_job(tmp_path / "j", results))

    assert report.cost_cells(job)[1:3] == ["$4.00", "$4.00"]


def test_advisor_cost_is_unknown_when_a_consult_was_unpriced(tmp_path):
    priced = trial_result(reward=1.0)
    priced["agent_result"]["metadata"] = {"advisor_cost_usd": 0.25}
    unpriced = trial_result(reward=1.0)
    unpriced["agent_result"]["metadata"] = {"advisor_cost_usd": None}
    job = report.load_job(write_job(tmp_path / "j", [priced, unpriced]))

    assert report.advisor_cost_cell(job) == report.UNKNOWN


def test_load_job_reads_the_arm_from_config(tmp_path):
    kwargs = {"effort": "high", "advisor": "zai/glm-5.4"}
    job = report.load_job(write_job(tmp_path / "j", [], kwargs=kwargs))

    assert (job.agent, job.model, job.effort, job.advisor) == (
        "summer",
        "zai/glm-5.3-flash",
        "high",
        "zai/glm-5.4",
    )


def test_resolve_job_reports_a_missing_job(tmp_path):
    with pytest.raises(FileNotFoundError):
        report.resolve_job("nope", tmp_path)
