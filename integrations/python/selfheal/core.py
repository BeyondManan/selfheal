"""Framework-agnostic selfheal client.

Every framework adapter in this package is a thin translation of these
methods into that framework's tool type. The client speaks to the Rust
``selfheal`` binary over its ``--json`` CLI (same surface the MCP server and
the agent skill use) via subprocess — no server, no API key, state in one
SQLite file.

Exit-code contract (mirrored in :class:`SelfhealError`):
0 ok · 1 domain failure · 2 validation failure · 3 healing required ·
4 config failure. Methods return the parsed JSON document; failures raise.
"""
from __future__ import annotations

import json
import os
import subprocess
from typing import Any, Optional


class SelfhealError(RuntimeError):
    def __init__(self, message: str, *, exit_code: int = 1, payload: Any = None):
        super().__init__(message)
        self.exit_code = exit_code
        self.payload = payload


class SelfhealClient:
    def __init__(self, binary: str = "selfheal", db: Optional[str] = None,
                 workspace: Optional[str] = None, timeout: float = 120.0):
        self.binary = binary
        self.db = db
        self.workspace = workspace
        self.timeout = timeout

    # ── transport ───────────────────────────────────────────────────
    def _argv(self, *args: str) -> list[str]:
        argv = [self.binary]
        if self.db:
            argv += ["--db", self.db]
        if self.workspace:
            argv += ["--workspace", self.workspace]
        argv += ["--json", *args]
        return argv

    def call(self, *args: str, stdin: Optional[str] = None,
             check: bool = True) -> tuple[int, Any]:
        """Run one CLI command; returns (exit_code, parsed_json)."""
        try:
            p = subprocess.run(self._argv(*args), capture_output=True, text=True,
                               input=stdin, timeout=self.timeout)
        except FileNotFoundError as e:
            raise SelfhealError(
                f"selfheal binary '{self.binary}' not found — build it "
                f"(cargo build --release in selfheal-rs) or pass binary=...") from e
        except subprocess.TimeoutExpired as e:
            raise SelfhealError(f"selfheal {' '.join(args[:3])} timed out") from e
        payload: Any = None
        if p.stdout.strip():
            try:
                payload = json.loads(p.stdout)
            except json.JSONDecodeError:
                payload = {"raw": p.stdout}
        if check and p.returncode != 0:
            msg = ""
            if isinstance(payload, dict):
                msg = str(payload.get("error") or "")
            raise SelfhealError(msg or (p.stderr.strip() or p.stdout.strip()
                                         or f"selfheal exited {p.returncode}"),
                                exit_code=p.returncode, payload=payload)
        return p.returncode, payload

    # ── health / workspace ──────────────────────────────────────────
    def doctor(self) -> dict: return self.call("doctor")[1]
    def init(self, seed: bool = False) -> dict:
        return self.call("init", *(["--seed"] if seed else []))[1]
    def stats(self) -> dict: return self.call("stats")[1]
    def schema(self) -> dict: return self.call("schema")[1]

    # ── agents & tools ──────────────────────────────────────────────
    def create_agent(self, name: str, prompt: str = "") -> dict:
        args = ["agent", "create", name]
        if prompt:
            args += ["--prompt", prompt]
        return self.call(*args)[1]

    def list_agents(self) -> list: return self.call("agent", "list")[1]
    def get_agent(self, who: str) -> dict: return self.call("agent", "get", who)[1]

    def add_tool(self, agent: str, name: str, code: str, description: str = "",
                 runtime: str = "python") -> dict:
        return self.call("tool", "add", "--agent", agent, "--name", name,
                         "--desc", description, "--code", code,
                         "--runtime", runtime)[1]

    def list_tools(self, agent: str) -> list:
        return self.call("tool", "list", "--agent", agent)[1]

    # ── execution ───────────────────────────────────────────────────
    def run_tool(self, agent: str, tool: str, args: Optional[dict] = None,
                 thoughts: Optional[str] = None, prompt: Optional[str] = None,
                 timeout: int = 10, cache: bool = False,
                 raise_on_failure: bool = True) -> dict:
        """Execute one tool. Returns the ExecutionLog JSON.

        With raise_on_failure=False, returns the log even on tool failure
        (exit 1) or healing-required (exit 3) instead of raising — handy when
        the agent loop wants to inspect strikes/fingerprints itself.
        """
        argv = ["run", "--agent", agent, "--tool", tool,
                "--args", json.dumps(args or {}), "--timeout", str(timeout)]
        if thoughts:
            argv += ["--thoughts", thoughts]
        if prompt:
            argv += ["--prompt", prompt]
        if cache:
            argv.append("--cache")
        code, payload = self.call(*argv, check=False)
        if code == 3:
            err = SelfhealError(f"healing required for tool '{tool}' (see log)",
                                exit_code=3, payload=payload)
            if raise_on_failure:
                raise err
            return payload
        if code != 0 and raise_on_failure:
            raise SelfhealError(f"tool '{tool}' failed", exit_code=code, payload=payload)
        return payload

    def run_plan(self, plan: dict, timeout: int = 10) -> list[dict]:
        """Run a plan dict (agent/prompt/steps, optional DAG id/depends_on).

        Returns the NDJSON events as a list of dicts."""
        argv = [self.binary]
        if self.db:
            argv += ["--db", self.db]
        if self.workspace:
            argv += ["--workspace", self.workspace]
        argv += ["plan", "--file", "-", "--timeout", str(timeout)]
        p = subprocess.run(argv, input=json.dumps(plan), capture_output=True,
                           text=True, timeout=self.timeout)
        events = [json.loads(l) for l in p.stdout.splitlines() if l.strip()]
        if p.returncode == 3:
            raise SelfhealError("plan halted: healing required", exit_code=3, payload=events)
        if p.returncode != 0:
            raise SelfhealError(p.stderr.strip() or "plan failed",
                                exit_code=p.returncode, payload=events)
        return events

    # ── logs / bugs / memory ────────────────────────────────────────
    def list_logs(self, agent: Optional[str] = None, status: Optional[str] = None,
                  limit: int = 50) -> list:
        argv = ["log", "list", "--limit", str(limit)]
        if agent:
            argv += ["--agent", agent]
        if status:
            argv += ["--status", status]
        return self.call(*argv)[1]

    def get_log(self, log_id: int) -> dict:
        return self.call("log", "get", str(log_id))[1]

    def bugs(self) -> list:
        return self.call("bugs", "list")[1]["bugs"]

    def search_memory(self, query: str, limit: int = 5) -> list:
        return self.call("memory", query, "--limit", str(limit))[1]["hits"]

    def report(self) -> dict: return self.call("report")[1]

    # ── healing ─────────────────────────────────────────────────────
    def heal_prompt(self, log_id: int) -> dict:
        """{system_prompt, user_prompt, error_analysis, ...} for your LLM."""
        return self.call("heal", "prompt", "--log", str(log_id))[1]

    def heal_analyze(self, log_id: int) -> dict:
        return self.call("heal", "analyze", "--log", str(log_id))[1]

    def heal_recipes(self) -> list:
        return self.call("heal", "recipes")[1]

    def heal_auto_fix(self, log_id: int, apply: bool = False) -> dict:
        return self.call("heal", "auto-fix", "--log", str(log_id),
                         *(["--apply"] if apply else []))[1]

    def heal_propose(self, patch_code: str, log_id: Optional[int] = None,
                     tool: Optional[str] = None, agent: Optional[str] = None,
                     apply: bool = False) -> dict:
        """Validate a patch (fenced code ok). apply=True stores it PENDING."""
        argv = ["heal", "propose", "--patch-file", "-"]
        if log_id is not None:
            argv += ["--log", str(log_id)]
        if tool:
            argv += ["--tool", tool]
        if agent:
            argv += ["--agent", agent]
        if apply:
            argv.append("--apply")
        return self.call(*argv, stdin=patch_code)[1]

    def heal_verify(self, patch_id: int, fuzz: int = 0) -> dict:
        argv = ["heal", "verify", "--patch", str(patch_id), "--fuzz", str(fuzz)]
        return self.call(*argv)[1]

    def heal_revert(self, patch_id: int) -> dict:
        return self.call("heal", "revert", "--patch", str(patch_id))[1]

    def heal_shadow(self, patch_id: int) -> dict:
        return self.call("heal", "shadow", "--patch", str(patch_id))[1]

    # ── orchestration: handoffs + board ─────────────────────────────
    def handoff_add(self, frm: str, to: str, payload: Optional[dict] = None,
                    kind: str = "task", log_id: Optional[int] = None) -> dict:
        argv = ["handoff", "add", "--from", frm, "--to", to, "--kind", kind,
                "--payload", json.dumps(payload or {})]
        if log_id is not None:
            argv += ["--log", str(log_id)]
        return self.call(*argv)[1]

    def handoff_claim(self, agent: str, kind: Optional[str] = None) -> Optional[dict]:
        argv = ["handoff", "claim", agent]
        if kind:
            argv += ["--kind", kind]
        return self.call(*argv)[1].get("claimed")

    def handoff_done(self, handoff_id: int, status: str = "DONE") -> dict:
        return self.call("handoff", "done", str(handoff_id), "--status", status)[1]

    def board_post(self, author: str, topic: str, body: str) -> dict:
        return self.call("board", "post", "--author", author,
                         "--topic", topic, "--body", body)[1]

    def board_list(self, topic: Optional[str] = None, limit: int = 50) -> list:
        argv = ["board", "list", "--limit", str(limit)]
        if topic:
            argv += ["--topic", topic]
        return self.call(*argv)[1]


def binary_env(binary: str, db: Optional[str]) -> dict:
    """Env dict pinning SELFHEAL_DB for MCP stdio launches."""
    env = dict(os.environ)
    if db:
        env["SELFHEAL_DB"] = db
    return env
