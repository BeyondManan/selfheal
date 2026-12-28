#!/usr/bin/env python3
"""Harness support e2e: install sample across tiers/formats, parse configs,
MCP handshake via generated config command, uninstall restores, HTTP MCP,
prompts/resources, catalog + matrix."""
import json, os, pathlib, subprocess, sys, tempfile, time, urllib.request, urllib.error

BIN = sys.argv[1] if len(sys.argv) > 1 else str(pathlib.Path(__file__).parent.parent / "target/release/selfheal")
tmp = pathlib.Path(tempfile.mkdtemp(prefix="selfheal-harness-"))
proj = tmp / "proj"; proj.mkdir()
DB = str(tmp / "t.db")
fails = []
def sh(args, expect=0, cwd=None, inp=None):
    p = subprocess.run(args, capture_output=True, text=True, cwd=cwd or proj, input=inp)
    ok = p.returncode == expect
    print(f"[{'OK ' if ok else 'FAIL'}] {' '.join(map(str,args[1:4]))} -> {p.returncode} (want {expect})")
    if not ok: fails.append((args, p.returncode, p.stdout[:400], p.stderr[:400]))
    return p
def shj(args, expect=0, cwd=None):
    p = sh(args, expect, cwd)
    try: return json.loads(p.stdout), p
    except Exception: fails.append(("json-parse", args, p.stdout[:300])); return {}, p

# registry = 50
out, _ = shj([BIN, "--db", DB, "--json", "harness", "list"])
assert out["count"] == 50, out
ids = {h["id"] for h in out["harnesses"]}
for want in ("claude-code","codex","cursor","copilot","gemini-cli","opencode","pi","muse-code",
             "antigravity","devin","factory-droid","grok-build","windsurf","kiro","cline","kilo-code",
             "aider","openhands","qwen-code","mistral-vibe","zed","trae","qoder","junie","amp","warp",
             "continue","roo-code","goose","codebuff","augment","cosine-genie","jules","mini-swe-agent",
             "crush","openclaw","hermes-agent","deep-agents","autogen","crewai","langgraph",
             "openai-agents-sdk","claude-agent-sdk","google-adk","semantic-kernel","pydantic-ai",
             "agno","mastra","llamaindex-workflows","sakana-code"):
    assert want in ids, want

# pre-existing user config must survive merge
(proj / ".mcp.json").write_text(json.dumps({"mcpServers": {"other": {"command": "x", "args": []}}, "keep": 1}))
(proj / "AGENTS.md").write_text("# mine\n")
for hid in ("claude-code", "codex", "cursor", "copilot", "gemini-cli", "opencode", "zed", "continue",
            "goose", "crush", "pydantic-ai", "aider", "hermes-agent"):
    out, _ = shj([BIN, "--json", "harness", "install", "--harness", hid])
    assert out["harnesses"], hid

def load(p):
    return json.loads(pathlib.Path(p).read_text()) if pathlib.Path(p).exists() else None
assert load(proj/".mcp.json")["mcpServers"]["other"], "merge clobbered existing server"
assert "selfheal" in load(proj/".mcp.json")["mcpServers"]
assert "selfheal" in (load(proj/".cursor/mcp.json") or {}).get("mcpServers", {})
vs = load(proj/".vscode/mcp.json") or {}
assert "selfheal" in vs.get("servers", {}), vs
oc = load(proj/"opencode.json") or {}
assert oc.get("mcp", {}).get("selfheal", {}).get("type") == "local", oc
zed = load(proj/".zed/settings.json") or {}
assert "selfheal" in zed.get("context_servers", {}), zed
assert "[mcp_servers.selfheal]" in (proj/".codex/config.toml").read_text()
assert "selfheal" in (proj/".continue/config.yaml").read_text()
assert "selfheal" in (proj/".goose/config.yaml").read_text()
gem = load(proj/".gemini/settings.json") or {}
assert "selfheal" in gem.get("mcpServers", {}), gem
assert "# mine" in (proj/"AGENTS.md").read_text() and "selfheal:begin" in (proj/"AGENTS.md").read_text()
assert (proj/".claude/skills/selfheal/SKILL.md").exists()
assert (proj/".agents/skills/selfheal/SKILL.md").exists()
assert (proj/"selfheal-examples/selfheal-pydantic-ai.py").exists()
assert (proj/"CONVENTIONS.md").exists() or (proj/"AGENTS.md").exists()

# MCP handshake using the command from the merged claude config, + prompts/resources
cmd = load(proj/".mcp.json")["mcpServers"]["selfheal"]["command"]
reqs = "\n".join(json.dumps(x) for x in [
    {"jsonrpc":"2.0","id":1,"method":"initialize","params":{}},
    {"jsonrpc":"2.0","id":2,"method":"tools/list"},
    {"jsonrpc":"2.0","id":3,"method":"prompts/list"},
    {"jsonrpc":"2.0","id":4,"method":"resources/list"},
    {"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"selfheal://stats"}},
]) + "\n"
p = subprocess.run([cmd, "mcp"], capture_output=True, text=True, input=reqs,
                   env={**os.environ, "SELFHEAL_DB": DB})
lines = [json.loads(l) for l in p.stdout.strip().splitlines() if l.strip()]
assert len(lines) == 5, (p.returncode, p.stdout, p.stderr)
assert any(t["name"] == "selfheal_run_tool" for t in lines[1]["result"]["tools"])
assert lines[2]["result"]["prompts"], lines[2]
assert lines[4]["result"]["contents"], lines[4]

# doctor + dry-run + uninstall restores user content
out, _ = shj([BIN, "--json", "harness", "doctor", "--harness", "claude-code"])
assert out["harnesses"][0]["skill_installed"] and out["harnesses"][0]["mcp_registered"], out
sh([BIN, "--json", "harness", "uninstall", "--harness", "claude-code"], 0)
sh([BIN, "--json", "harness", "uninstall", "--harness", "copilot"], 0)
m = load(proj/".mcp.json")
assert "selfheal" not in m["mcpServers"] and "other" in m["mcpServers"] and m["keep"] == 1, m
assert "selfheal:begin" not in (proj/"AGENTS.md").read_text()
assert not (proj/".claude/skills/selfheal").exists()

# catalog + matrix
p = sh([BIN, "harness", "catalog"])
out = json.loads(p.stdout)
assert out["skills"][0]["name"] == "selfheal", out
p = sh([BIN, "harness", "matrix"])
assert "| Claude Code" in p.stdout and "50" not in p.stdout[:10] or "| Claude Code" in p.stdout

# HTTP MCP: token required
port = 17337
srv = subprocess.Popen([BIN, "--db", DB, "mcp", "--http", "--port", str(port), "--token", "sekret"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    for _ in range(50):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1) as r:
                assert r.status == 200; break
        except Exception: time.sleep(0.1)
    body = json.dumps({"jsonrpc":"2.0","id":9,"method":"tools/list"}).encode()
    try:
        urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}/mcp", data=body), timeout=3)
        fails.append(("http-no-token-accepted",))
    except urllib.error.HTTPError as e:
        assert e.code == 401, e.code
    req = urllib.request.Request(f"http://127.0.0.1:{port}/mcp", data=body,
                                   headers={"Authorization": "Bearer sekret", "content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=3) as r:
        resp = json.load(r)
    assert any(t["name"] == "selfheal_stats" for t in resp["result"]["tools"]), resp
    print("[OK ] http mcp token + tools/list")
finally:
    srv.terminate()

# setup (detects nothing in clean proj -> still installs fallback) + hook no-crash
out, _ = shj([BIN, "--json", "setup", "--dry-run"])
assert "installed" in out
p = subprocess.run([BIN, "--db", DB, "--json", "hook", "claude-code"], capture_output=True, text=True, input="{}")
assert p.returncode == 0, (p.stdout, p.stderr)

print("\nFAILURES:", len(fails))
for f in fails: print(f)
sys.exit(1 if fails else 0)
