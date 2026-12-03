"""Tests for bench/harbor/summer_agent.py.

Run with: ``uvx --with pydantic pytest -q bench/harbor``.
"""

from __future__ import annotations

import importlib.util
import sys
import types
from pathlib import Path
from types import SimpleNamespace

from pydantic import BaseModel


# ========================================================================
# Harbor stubs (when pytest runs without harbor installed)
# ========================================================================


def _install_harbor_stubs() -> None:
    """Register minimal ``harbor`` modules so ``summer_agent`` can import."""
    if importlib.util.find_spec("harbor") is not None:
        return

    class _Cli:
        def __init__(self, flag: str) -> None:
            self.flag = flag

    class _InstalledAgentOptions(BaseModel):
        pass

    class _BaseInstalledAgent:
        def __init__(self, options: _InstalledAgentOptions) -> None:
            self.options = options

        def build_cli_flags(self) -> str:
            parts: list[str] = []
            for name, field in type(self.options).model_fields.items():
                cli = next((m for m in field.metadata if isinstance(m, _Cli)), None)
                if cli is None:
                    continue
                value = getattr(self.options, name)
                if value is None or value is False:
                    continue
                parts.append(cli.flag if value is True else f"{cli.flag} {value}")
            return " ".join(parts)

    class _ModelApiFormat:
        ANTHROPIC_MESSAGES = "anthropic_messages"
        OPENAI_CHAT_COMPLETIONS = "openai_chat_completions"

    class _Passthrough:
        def __init__(self, *args: object, **kwargs: object) -> None:
            pass

    def _with_prompt_template(fn):
        return fn

    modules: dict[str, dict[str, object]] = {
        "harbor": {},
        "harbor.agents": {},
        "harbor.agents.agent_auth_resolution": {"ModelConnectionSpec": _Passthrough},
        "harbor.agents.capabilities": {"AgentCapabilities": _Passthrough},
        "harbor.agents.installed": {},
        "harbor.agents.installed.base": {
            "BaseInstalledAgent": _BaseInstalledAgent,
            "with_prompt_template": _with_prompt_template,
        },
        "harbor.agents.options": {
            "Cli": _Cli,
            "InstalledAgentOptions": _InstalledAgentOptions,
        },
        "harbor.environments": {},
        "harbor.environments.base": {"BaseEnvironment": object},
        "harbor.models": {},
        "harbor.models.agent": {},
        "harbor.models.agent.context": {"AgentContext": object},
        "harbor.models.model_api_format": {"ModelApiFormat": _ModelApiFormat},
        "harbor.models.trial": {},
        "harbor.models.trial.paths": {"EnvironmentPaths": object},
    }
    for name, attrs in modules.items():
        mod = types.ModuleType(name)
        if not attrs:
            mod.__path__ = []
        for key, value in attrs.items():
            setattr(mod, key, value)
        sys.modules.setdefault(name, mod)


_install_harbor_stubs()

import summer_agent  # noqa: E402


# ========================================================================
# Helpers
# ========================================================================


def _make_env(tmp_path: Path, task_toml: str | None = None) -> SimpleNamespace:
    env_dir = tmp_path / "environment"
    env_dir.mkdir()
    if task_toml is not None:
        (tmp_path / "task.toml").write_text(task_toml)
    return SimpleNamespace(environment_dir=env_dir)


def _make_agent(**options: object) -> summer_agent.Summer:
    agent = summer_agent.Summer.__new__(summer_agent.Summer)
    agent.options = summer_agent.SummerOptions(**options)
    return agent


# ========================================================================
# Time-limit default from task.toml
# ========================================================================


def test_task_time_limit_subtracts_margin_from_task_toml(tmp_path: Path) -> None:
    env = _make_env(tmp_path, "[agent]\ntimeout_sec = 900\n")
    assert summer_agent._task_time_limit(env) == 840


def test_task_time_limit_accepts_float_timeout(tmp_path: Path) -> None:
    env = _make_env(tmp_path, "[agent]\ntimeout_sec = 600.0\n")
    assert summer_agent._task_time_limit(env) == 540


def test_task_time_limit_missing_file_returns_none(tmp_path: Path) -> None:
    env = _make_env(tmp_path)
    assert summer_agent._task_time_limit(env) is None


def test_task_time_limit_missing_key_returns_none(tmp_path: Path) -> None:
    env = _make_env(tmp_path, "[verifier]\ntimeout_sec = 300\n")
    assert summer_agent._task_time_limit(env) is None


def test_task_time_limit_timeout_not_above_margin_returns_none(tmp_path: Path) -> None:
    env = _make_env(tmp_path, "[agent]\ntimeout_sec = 60\n")
    assert summer_agent._task_time_limit(env) is None


def test_cli_flags_uses_task_toml_default_when_unset(tmp_path: Path) -> None:
    env = _make_env(tmp_path, "[agent]\ntimeout_sec = 900\n")
    agent = _make_agent()
    flags = agent._cli_flags(env)
    assert "--time-limit 840" in flags


def test_cli_flags_omits_time_limit_when_task_toml_missing(tmp_path: Path) -> None:
    env = _make_env(tmp_path)
    agent = _make_agent()
    flags = agent._cli_flags(env)
    assert "--time-limit" not in flags


def test_cli_flags_prefers_explicit_time_limit(tmp_path: Path) -> None:
    env = _make_env(tmp_path, "[agent]\ntimeout_sec = 900\n")
    agent = _make_agent(time_limit=300)
    flags = agent._cli_flags(env)
    assert "--time-limit 300" in flags
    assert "--time-limit 840" not in flags
