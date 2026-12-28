#!/usr/bin/env python3
"""Feature e2e: fingerprints, auto-fix, report, DAG+cache, shadow, fuzz,
git-export, watch, workspace+handoff. Run after cargo build --release."""
import json, subprocess, sys, tempfile, os, pathlib

BIN = sys.argv[1] if len(sys.argv) > 1 else str(pathlib.Path(__file__).parent.parent / "target/release/selfheal")
ROOT = pathlib.Path(__file__).parent.parent
tmp = tempfile.mkdtemp(prefix="selfheal-feat-")
DB = os.path.join(tmp, "t.db")
fails = []
def run(args, expect=None, inp=None, extra=None):
    cmd = [BIN] + (extra or ["--db", DB, "--json"]) + args
    p = subprocess.run(cmd, capture_output=True, text=True, input=inp)
    try: out = json.loads(p.stdout) if p.stdout.strip().startswith(("{", "[")) else {}
    except Exception: out = {"_raw": p.stdout[:300]}
    ok = expect is None or p.returncode == expect
    print(f"[{'OK ' if ok else 'FAIL'}] {' '.join(args[:3])} -> {p.returncode} (want {expect})")
    if not ok: fails.append((args, p.returncode, p.stdout[:500], p.stderr[:300]))
    return p.returncode, out, p

run(["init", "--seed"], 0)
run(["agent", "create", "t"], 0)
run(["tool", "add", "--agent", "t", "--name", "add_tool", "--file", str(ROOT / "examples/tools/buggy_adder.py")], 0)

# fingerprints: same bug strikes 1,2 ; different bug resets to 1
_, o1, _ = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":1,"b":2}'], 1)
_, o2, _ = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":9,"b":7}'], 1)
assert o1["strikes"] == 1 and o2["strikes"] == 2, (o1, o2)
assert o1["fingerprint"] and o1["fingerprint"] == o2["fingerprint"], (o1, o2)
_, o3, _ = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":1}'], 1)  # missing-arg TypeError: different bug
assert o3["fingerprint"] != o1["fingerprint"] and o3["strikes"] == 1, o3
bad_log = o2["id"]
_, bugs, _ = run(["bugs", "list"], 0)
assert any(b["count"] >= 2 for b in bugs["bugs"]), bugs
_, bg, _ = run(["bugs", "get", o1["fingerprint"][:12]], 0)
assert len(bg["logs"]) >= 2, bg

# auto-fix recipes
_, recs, _ = run(["heal", "recipes"], 0)
assert len(recs) == 5, recs
_, af, _ = run(["heal", "auto-fix", "--log", str(bad_log)], 0)
print("auto-fix:", af.get("recipe"), af.get("explanation"))
assert af["validated"] is True and af["applied"] is False, af
_, af2, _ = run(["heal", "auto-fix", "--log", str(bad_log), "--apply"], 0)
patch_id = af2["patch_id"]
_, vf, _ = run(["heal", "verify", "--patch", str(patch_id), "--fuzz", "16"], 0)
assert vf["status"] == "VERIFIED", vf
_, rr, _ = run(["run", "--agent", "t", "--tool", "add_tool", "--args", '{"a":2,"b":3}'], 0)
assert rr["output"] == 5, rr

# shadow A/B + fuzz standalone
fix = os.path.join(tmp, "sub.txt")
pathlib.Path(fix).write_text("```python\ndef add_tool(a: int, b: int) -> int:\n    return a - b\n```")
_, prop, _ = run(["heal", "propose", "--tool", "add_tool", "--agent", "t", "--patch-file", fix, "--apply"], 0)
sub_patch = prop["patch_id"]
_, sh, _ = run(["heal", "shadow", "--patch", str(sub_patch)], 0)
print("shadow:", sh["shadow"]["total"], "changed:", sh["shadow"]["changed"], "regr:", len(sh["shadow"]["regressions"]))
assert sh["shadow"]["changed"] >= 1 and len(sh["shadow"]["regressions"]) == 0, sh
run(["heal", "revert", "--patch", str(sub_patch)], 0)
_, fz, _ = run(["heal", "fuzz", "--tool", "add_tool", "--agent", "t", "--cases", "12"], 0)
assert fz["current_passed"] == 12, fz
_, fz2, _ = run(["heal", "fuzz", "--tool", "add_tool", "--agent", "t", "--cases", "12", "--patch-file", fix], 0)
assert fz2["patched_passed"] == 12, fz2  # a-b still runs (values differ, no crash)

# report json + html
_, rep, _ = run(["report"], 0)
assert any(t["tool"] == "add_tool" for t in rep["tools"]), rep
assert rep["healing"]["verified"] >= 1, rep
html_path = os.path.join(tmp, "r.html")
run(["report", "--out", html_path], 0)
assert "<table>" in pathlib.Path(html_path).read_text()

# DAG plan + cache (second run hits cache)
plan = {"agent": "demo", "prompt": "p", "steps": [
    {"id": "s1", "tool": "upper_text", "args": {"text": "hi"}, "thoughts": "up"},
    {"id": "s2", "tool": "word_count", "args": {"text": "a b c"}, "depends_on": ["s1"], "thoughts": "wc"},
    {"id": "s3", "tool": "upper_text", "args": {"text": "hi"}, "depends_on": ["s1"], "thoughts": "up again"}]}
pf = os.path.join(tmp, "plan.json"); pathlib.Path(pf).write_text(json.dumps(plan))
for trial in (1, 2):
    p = subprocess.run([BIN, "--db", DB, "plan", "--file", pf], capture_output=True, text=True)
    assert p.returncode == 0, (p.returncode, p.stdout, p.stderr)
    if trial == 2: assert '"cached":true' in p.stdout, p.stdout
print("DAG+cache ok")

# git export
repo = pathlib.Path(tmp) / "repo"; repo.mkdir()
for cmd in (["git", "init", "-q"], ["git", "config", "user.email", "t@t.t"], ["git", "config", "user.name", "T"]):
    subprocess.run(cmd, cwd=repo, check=True)
(repo / "README").write_text("x\n")
subprocess.run(["git", "add", "-A"], cwd=repo, check=True)
subprocess.run(["git", "commit", "-qm", "init"], cwd=repo, check=True)
_, ge, _ = run(["heal", "git-export", "--patch", str(patch_id), "--repo", str(repo), "--commit"], 0)
assert ge["commit"], ge
assert (repo / ".selfheal/patches" / f"patch-{patch_id}" / "PR.md").exists()
branch = subprocess.run(["git", "branch", "--show-current"], cwd=repo, capture_output=True, text=True).stdout.strip()
assert branch.startswith("selfheal/"), branch

# watch --once: create then update
wdir = pathlib.Path(tmp) / "watchtools"; wdir.mkdir()
(wdir / "watchme.py").write_text('def watchme(text: str) -> str:\n    return text\n')
_, w1, _ = run(["watch", "--agent", "demo", "--once", str(wdir)], 0, extra=["--db", DB, "--json"])
assert "watchme" in w1["created"], w1
(wdir / "watchme.py").write_text('def watchme(text: str) -> str:\n    return text + "!"\n')
_, w2, _ = run(["watch", "--agent", "demo", "--once", str(wdir)], 0, extra=["--db", DB, "--json"])
assert "watchme" in w2["updated"], w2
_, wr, _ = run(["run", "--agent", "demo", "--tool", "watchme", "--args", '{"text":"hey"}'], 0)
assert wr["output"] == "hey!", wr

# workspace + handoff
ws = pathlib.Path(tmp) / "wsproj"
_, wsr, _ = run(["--workspace", str(ws), "stats"], 0, extra=["--json"])
assert (ws / ".selfheal/selfheal.db").exists(), list(ws.rglob("*"))
_, ho, _ = run(["handoff", "add", "--from", "alice", "--to", "bob", "--kind", "heal", "--log", str(bad_log), "--payload", '{"x":1}'], 0)
_, cl, _ = run(["handoff", "claim", "bob"], 0)
assert cl["claimed"] and cl["claimed"]["id"] == ho["id"], cl
run(["handoff", "done", str(ho["id"])], 0)
_, cl2, _ = run(["handoff", "claim", "bob"], 0)
assert cl2["claimed"] is None, cl2

print("\nFAILURES:", len(fails))
for f in fails: print(f)
sys.exit(1 if fails else 0)
