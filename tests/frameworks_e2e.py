#!/usr/bin/env python3
"""Framework integrations e2e: drive the full heal loop through the Python
core client (the transport every adapter wraps), verify lazy adapter imports,
and the Rust orchestration primitives (capabilities, board, kind-filtered claim).
Run after cargo build --release."""
import json, os, pathlib, subprocess, sys, tempfile

ROOT = pathlib.Path(__file__).parent.parent
BIN = sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "target/release/selfheal")
sys.path.insert(0, str(ROOT / "integrations/python"))
tmp = tempfile.mkdtemp(prefix="selfheal-fw-")
DB = os.path.join(tmp, "t.db")
fails = []
def check(name, cond, extra=""):
    print(f"[{'OK ' if cond else 'FAIL'}] {name} {extra if not cond else ''}")
    if not cond: fails.append((name, extra))

from selfheal import SelfhealClient, SelfhealError

c = SelfhealClient(binary=BIN, db=DB)
d = c.doctor(); check("doctor", d["healthy"], str(d))
c.init(seed=True)
c.create_agent("orch", "planner", )
# buggy tool through the client
code = (ROOT / "examples/tools/buggy_adder.py").read_text()
c.add_tool("orch", "add_tool", code, "adds numbers (buggy)")

# run 3x same bug via client (raise_on_failure=False keeps logs)
logs = [c.run_tool("orch", "add_tool", {"a": 1, "b": 2}, raise_on_failure=False) for _ in range(3)]
check("strikes reach healing", logs[-1]["strikes"] == 3, str(logs[-1].get("strikes")))
check("fingerprint stable", logs[0]["fingerprint"] == logs[2]["fingerprint"] and logs[0]["fingerprint"], str(logs[0]))
bad = logs[-1]["id"]

# heal via prompt + propose + verify, all through the client
prompt = c.heal_prompt(bad)
check("heal_prompt shape", "add_tool" in prompt["user_prompt"] and prompt["error_analysis"]["error_type"] == "TypeError", str(prompt)[:300])
fix = "```python\ndef add_tool(a: int, b: int) -> int:\n    return a + b\n```"
prop = c.heal_propose(fix, log_id=bad, apply=True)
check("propose applied", prop.get("applied") is True and prop.get("patch_id"), str(prop))
ver = c.heal_verify(prop["patch_id"], fuzz=8)
check("verify VERIFIED (fuzz gate)", ver["status"] == "VERIFIED", str(ver))
check("tool now works", c.run_tool("orch", "add_tool", {"a": 2, "b": 3})["output"] == 5)

# auto-fix path on a fresh buggy tool
c.add_tool("orch", "add_tool2", code.replace("add_tool", "add_tool2"), "buggy2")
l1 = c.run_tool("orch", "add_tool2", {"a": 5, "b": 6}, raise_on_failure=False)
af = c.heal_auto_fix(l1["id"], apply=True)
check("auto-fix applied", af.get("recipe") == "concat-str-strip" and af.get("applied"), str(af)[:300])
check("auto-fix verify", c.heal_verify(af["patch_id"])["status"] == "VERIFIED")

# bugs + report + memory through client
check("bugs deduped", any(b["count"] >= 3 for b in c.bugs()), str(c.bugs()))
rep = c.report()
check("report verified>=2", rep["healing"]["verified"] >= 2, str(rep["healing"]))
check("memory hits", len(c.search_memory("TypeError concatenate")) >= 1)

# plan through client (DAG + cache semantics exercised in features_e2e; here basic sequential)
events = c.run_plan({"agent": "demo", "prompt": "x", "steps": [
    {"tool": "upper_text", "args": {"text": "hi"}}]})
check("plan events", any(e["type"] == "final" for e in events), str(events))

# orchestration: capabilities + board + kind-filtered handoff claim (CLI surface)
def sh(*args):
    p = subprocess.run([BIN, "--db", DB, "--json", *args], capture_output=True, text=True)
    return p.returncode, (json.loads(p.stdout) if p.stdout.strip() else {})
rc, ag = sh("agent", "create", "healer-1", "--capabilities", "healing,verify")
check("agent capabilities stored", ag.get("capabilities") == "healing,verify", str(ag))
rc, bp = sh("board", "post", "--author", "orch", "--topic", "healing", "--body", "add_tool healed, patch verified")
check("board post", rc == 0 and bp.get("id"), str(bp))
rc, bl = sh("board", "list", "--topic", "healing")
check("board list", rc == 0 and len(bl) >= 1 and "add_tool healed" in bl[0]["body"], str(bl))
c.handoff_add("orch", "healer-1", {"log": bad}, kind="task")
c.handoff_add("orch", "healer-1", {"log": bad}, kind="heal")
claimed = c.handoff_claim("healer-1", kind="heal")
check("kind-filtered claim", claimed and claimed["kind"] == "heal", str(claimed))
claimed2 = c.handoff_claim("healer-1")
check("remaining claim", claimed2 and claimed2["kind"] == "task", str(claimed2))
c.handoff_done(claimed["id"]); c.handoff_done(claimed2["id"])
bp2 = c.board_post("healer-1", "healing", "done via python client")
check("board via client", bp2.get("id") is not None, str(bp2))

# adapters: importable without frameworks; factories raise install hints
import selfheal.pydantic_ai as pai, selfheal.openai_agents as oai, selfheal.crewai as crew
import selfheal.autogen as ag, selfheal.google_adk as adk, selfheal.semantic_kernel as skk
import selfheal.agno as agno, selfheal.llamaindex as lli, selfheal.langchain_tools as lct
for name, fn in [("pydantic_ai", pai.make_toolset), ("openai_agents", oai.make_mcp_server),
                 ("crewai", crew.make_tools), ("google_adk", adk.make_toolset),
                 ("semantic_kernel", skk.make_plugin), ("agno", agno.make_tools),
                 ("llamaindex", lli.make_function_tools), ("langchain", lct.make_cli_tools)]:
    try:
        fn()
        check(f"adapter {name} lazy", False, "expected ImportError hint")
    except ImportError as e:
        check(f"adapter {name} lazy hint", "pip install" in str(e), str(e))
# autogen/langchain async factories are coroutines: just check they exist & hint via run
import asyncio
try:
    asyncio.run(ag.make_mcp_tools()); check("autogen lazy", False)
except ImportError as e:
    check("autogen lazy hint", "pip install" in str(e), str(e))
check("deep_agents skill dir exists", pathlib.Path(lct.deep_agents_skill_dir(), "SKILL.md").exists())
# core-client callables (no framework) from autogen adapter work against real binary
tools = ag.make_callables(c)
out = json.loads(tools["selfheal_run"]("orch", "add_tool", '{"a": 4, "b": 5}'))
check("autogen callable runs tool", out.get("output") == 9, str(out))

print("\nFAILURES:", len(fails))
for f in fails: print(f)
sys.exit(1 if fails else 0)
