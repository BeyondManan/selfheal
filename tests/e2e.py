#!/usr/bin/env python3
"""End-to-end test: break a tool 3x -> heal prompt -> propose -> verify.
Run: python3 tests/e2e.py [path-to-selfheal-binary]"""
import json, subprocess, sys, tempfile, os, pathlib

BIN = sys.argv[1] if len(sys.argv) > 1 else str(pathlib.Path(__file__).parent.parent / "target/release/selfheal")
ROOT = pathlib.Path(__file__).parent.parent
tmp = tempfile.mkdtemp(prefix="selfheal-e2e-")
DB = os.path.join(tmp, "test.db")
fails = []
def run(args, expect=None, inp=None):
    p = subprocess.run([BIN, "--db", DB, "--json"] + args, capture_output=True, text=True, input=inp)
    try: out = json.loads(p.stdout) if p.stdout.strip() else {}
    except Exception: out = {"_raw": p.stdout}
    status = "OK " if expect is None or p.returncode == expect else "FAIL"
    print(f"[{status}] {' '.join(args[:3])} -> exit {p.returncode} (want {expect})")
    if status == "FAIL": fails.append((args, p.returncode, p.stdout[:400], p.stderr[:400]))
    return p.returncode, out

# doctor + init + seed sanity
run(["doctor"], 0)
run(["init", "--seed"], 0)
rc, out = run(["run", "--agent", "demo", "--tool", "upper_text", "--args", '{"text":"hi"}'], 0)
assert out["output"] == "HI", out

# buggy tool: 3 strikes 
run(["agent", "create", "t"], 0)
run(["tool", "add", "--agent", "t", "--name", "add_tool", "--file", str(ROOT / "examples/tools/buggy_adder.py")], 0)
for i, want in enumerate([1, 1, 3], 1):
    rc, out = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":1,"b":2}'], want)
    assert out["status"] == "FAILED", out
    if i == 3: bad_log = out["id"]
print("traceback sample:", (out["error"] or "")[-200:])

# analysis + prompt
rc, out = run(["heal", "analyze", "--log", str(bad_log)], 0)
assert out["analysis"]["error_type"] == "TypeError", out
assert out["analysis"]["line_number"] is not None, out
rc, out = run(["heal", "prompt", "--log", str(bad_log)], 0)
assert "add_tool" in out["user_prompt"] and "TypeError" in out["user_prompt"], out

# negative gates: prose, dangerous import, signature change
prose = os.path.join(tmp, "prose.txt"); pathlib.Path(prose).write_text("Here is the fix: just add them properly.")
run(["heal", "propose", "--log", str(bad_log), "--patch-file", prose, "--apply"], 2)
evil = os.path.join(tmp, "evil.txt"); pathlib.Path(evil).write_text("```python\nimport os\ndef add_tool(a: int, b: int) -> int:\n    return a + b\n```")
rc, out = run(["heal", "propose", "--log", str(bad_log), "--patch-file", evil, "--apply"], 2)
sig = os.path.join(tmp, "sig.txt"); pathlib.Path(sig).write_text("```python\ndef add_tool(x: int, y: int) -> int:\n    return x + y\n```")
run(["heal", "propose", "--log", str(bad_log), "--patch-file", sig, "--apply"], 2)

# good patch: dry-run then apply then verify
fix = os.path.join(tmp, "fix.txt")
pathlib.Path(fix).write_text("```python\ndef add_tool(a: int, b: int) -> int:\n    \"\"\"Add two numbers.\"\"\"\n    return a + b\n```\n")
rc, out = run(["heal", "propose", "--log", str(bad_log), "--patch-file", fix], 0)
assert out["validated"] is True and out["applied"] is False, out
rc, out = run(["heal", "propose", "--log", str(bad_log), "--patch-file", fix, "--apply"], 0)
patch_id = out["patch_id"]; print("patch", patch_id, out["checks"])
rc, out = run(["heal", "verify", "--patch", str(patch_id)], 0)
assert out["status"] == "VERIFIED", out
rc, out = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":2,"b":3}'], 0)
assert out["output"] == 5, out

# bad patch -> REJECTED + revert
fix2 = os.path.join(tmp, "fix2.txt")
pathlib.Path(fix2).write_text("```python\ndef add_tool(a: int, b: int) -> int:\n    return a / b\n```")
rc, out = run(["heal", "propose", "--tool", "add_tool", "--agent", "t", "--patch-file", fix2, "--apply"], 0)
pid2 = out["patch_id"]
rc, out = run(["heal", "verify", "--patch", str(pid2), "--args", '{"a":1,"b":0}'], 1)
assert out["status"] == "REJECTED", out
rc, out = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":2,"b":3}'], 0)
assert out["output"] == 5, out  # reverted to verified a+b version

# plan + memory + chain + stats + export/import + import dir
plan = {"agent": "t", "prompt": "p", "steps": [{"tool": "add_tool", "args": {"a": 1, "b": 1}, "thoughts": "s"}]}
pf = os.path.join(tmp, "plan.json"); pathlib.Path(pf).write_text(json.dumps(plan))
p = subprocess.run([BIN, "--db", DB, "plan", "--file", pf], capture_output=True, text=True)
print("plan exit", p.returncode); assert p.returncode == 0 and "tool_result" in p.stdout, p.stdout
if p.returncode != 0: fails.append(("plan", p.returncode, p.stdout, p.stderr))
run(["memory", "TypeError"], 0)
run(["log", "chain"], 0)
run(["stats"], 0)
run(["schema"], 0)
run(["tool", "import", "--agent", "t", str(ROOT / "examples/tools")], 0)
run(["export", "--out", os.path.join(tmp, "ws.json")], 0)
run(["import", os.path.join(tmp, "ws.json")], 0)

# MCP smoke
mcp_in = "\n".join(json.dumps(x) for x in [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
    {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "selfheal_stats", "arguments": {}}},
]) + "\n"
p = subprocess.run([BIN, "--db", DB, "mcp"], capture_output=True, text=True, input=mcp_in)
lines = [json.loads(l) for l in p.stdout.strip().splitlines() if l.strip()]
print("mcp responses:", len(lines)); assert len(lines) == 3 and lines[1]["result"]["tools"], lines
if len(lines) != 3: fails.append(("mcp", p.returncode, p.stdout, p.stderr))

print("\nFAILURES:", len(fails))
for f in fails: print(f)
sys.exit(1 if fails else 0)
