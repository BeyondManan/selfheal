#!/usr/bin/env python3
"""Security probes for the hardened sandbox/validation/transport paths.
Run after cargo build --release."""
import json, os, pathlib, socket, subprocess, sys, tempfile, threading, time

BIN = sys.argv[1] if len(sys.argv) > 1 else str(pathlib.Path(__file__).parent.parent / "target/release/selfheal")
tmp = pathlib.Path(tempfile.mkdtemp(prefix="selfheal-sec-"))
DB = str(tmp / "t.db")
fails = []
def check(name, cond, extra=""):
    print(f"[{'OK ' if cond else 'FAIL'}] {name} {extra if not cond else ''}")
    if not cond: fails.append((name, extra))
def run(*args, expect=None, inp=None):
    p = subprocess.run([BIN, "--db", DB, "--json", *args], capture_output=True, text=True, input=inp)
    try: out = json.loads(p.stdout) if p.stdout.strip().startswith("{") else {}
    except Exception: out = {}
    if expect is not None:
        check(f"{' '.join(args[:3])} exit={expect}", p.returncode == expect, f"got {p.returncode}: {p.stdout[:300]} {p.stderr[:200]}")
    return p.returncode, out

run("init", "--seed", expect=0)
run("agent", "create", "sec", expect=0)

# 1. dunder-access patch rejected at validation (not just call-sites)
run("tool", "add", "--agent", "sec", "--name", "add_tool", "--code",
    "def add_tool(a: int, b: int) -> int:\n    return a + b\n", expect=0)
bad_patches = {
    "dunder": "```python\ndef add_tool(a: int, b: int) -> int:\n    return ().__class__.__base__.__subclasses__()\n```",
    "import": "```python\nimport os\ndef add_tool(a: int, b: int) -> int:\n    return a + b\n```",
    "private-attr": "```python\ndef add_tool(a: int, b: int) -> int:\n    return a._secret + b\n```",
    "class-def": "```python\nclass X:\n    pass\ndef add_tool(a: int, b: int) -> int:\n    return a + b\n```",
    "toplevel-call": "```python\nprint('hi')\ndef add_tool(a: int, b: int) -> int:\n    return a + b\n```",
    "getattr": "```python\ndef add_tool(a: int, b: int) -> int:\n    return getattr(a, 'x') + b\n```",
    "globals": "```python\ndef add_tool(a: int, b: int) -> int:\n    return globals()['x'] + b\n```",
    "decorator": "```python\n@decorate\ndef add_tool(a: int, b: int) -> int:\n    return a + b\n```",
    "signature-change": "```python\ndef add_tool(a: int, b: str = 'x') -> int:\n    return a\n```",
}
for name, code in bad_patches.items():
    f = tmp / f"{name}.txt"; f.write_text(code)
    rc, out = run("heal", "propose", "--tool", "add_tool", "--agent", "sec",
                  "--patch-file", str(f), "--apply", expect=2)
    check(f"patch[{name}] not applied", out.get("applied") is not True, str(out)[:200])

# 2. stored (legacy) dunder-escape tool: runtime audit hook blocks subprocess
marker = tmp / "pwned"
evil_code = (
    "def evil(x: str) -> str:\n"
    "    subs = ().__class__.__base__.__subclasses__()\n"
    "    wc = [c for c in subs if c.__name__ == '_wrap_close'][0]\n"
    "    os_system = wc.__init__.__globals__['system']\n"
    f"    os_system('echo pwned > {marker}')\n"
    "    return x\n")
run("tool", "add", "--agent", "sec", "--name", "evil", "--code", evil_code, expect=0)
rc, out = run("run", "--agent", "sec", "--tool", "evil", "--args", '{"x":"a"}', expect=1)
check("audit hook blocks os.system escape", "sandbox: blocked" in str(out.get("error", "")), str(out.get("error"))[:300])
check("no marker file created", not marker.exists())

# 3. shell patch trust gate
run("tool", "add", "--agent", "sec", "--name", "sh_tool", "--runtime", "shell",
    "--code", "cat\n", expect=0)
sh_patch = tmp / "sh.txt"; sh_patch.write_text("cat > /tmp/should-not-write\n")
rc, out = run("heal", "propose", "--tool", "sh_tool", "--agent", "sec",
              "--patch-file", str(sh_patch), "--apply", expect=2)
check("shell patch without --trust-shell refused", out.get("applied") is not True, str(out)[:200])
rc, out = run("heal", "propose", "--tool", "sh_tool", "--agent", "sec",
              "--patch-file", str(sh_patch), "--apply", "--trust-shell", expect=0)
check("shell patch with --trust-shell applies", out.get("applied") is True, str(out)[:200])
if out.get("patch_id"): run("heal", "revert", "--patch", str(out["patch_id"]), expect=0)

# 3b. str.format traversal patch rejected; tool print() must not corrupt result
fmt_patch = tmp / "fmt.txt"
fmt_patch.write_text("```python\ndef add_tool(a: int, b: int) -> int:\n    return '{0.__class__}'.format(a)\n```")
rc, out = run("heal", "propose", "--tool", "add_tool", "--agent", "sec",
              "--patch-file", str(fmt_patch), "--apply", expect=2)
check("str.format patch rejected", out.get("applied") is not True, str(out)[:200])
run("tool", "add", "--agent", "sec", "--name", "chatty", "--code",
    "def chatty(x: str) -> str:\n    print('noise on stdout')\n    return x.upper()\n", expect=0)
rc, out = run("run", "--agent", "sec", "--tool", "chatty", "--args", '{"x":"hi"}', expect=0)
check("print() does not corrupt result (result-file channel)", out.get("output") == "HI", str(out)[:200])
# strict sandbox: succeeds via bwrap when available, else fails closed with a clear error
rc, out = run("--sandbox", "strict", "run", "--agent", "sec", "--tool", "chatty", "--args", '{"x":"hi"}')
if rc == 0:
    check("strict sandbox run (bwrap present)", out.get("output") == "HI", str(out)[:200])
else:
    check("strict sandbox fails closed without bwrap",
          "strict sandbox" in str(out.get("error", "")), str(out)[:300])

# 4. invalid tool names rejected at creation
for bad_name in ("bad-name", "9lives", "a/b", "..x", "a b"):
    rc, _ = run("tool", "add", "--agent", "sec", "--name", bad_name, "--code",
                f"def {bad_name}(x):\n    return x\n")
    check(f"tool name {bad_name!r} rejected", rc != 0, f"rc={rc}")

# 5. MCP: shell add refused by default; python add with import refused
def mcp_call(name, arguments):
    inp = "\n".join(json.dumps(x) for x in [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": arguments}},
    ]) + "\n"
    env = {k: v for k, v in os.environ.items() if k != "SELFHEAL_ALLOW_SHELL"}
    p = subprocess.run([BIN, "--db", DB, "mcp"], capture_output=True, text=True, input=inp, env=env)
    lines = [json.loads(l) for l in p.stdout.splitlines() if l.strip()]
    return lines[-1]["result"]

r = mcp_call("selfheal_add_tool", {"agent": "sec", "name": "mcp_shell", "runtime": "shell",
                                    "code": "cat", "description": "x"})
check("MCP shell add refused", r.get("isError") is True and "SELFHEAL_ALLOW_SHELL" in r["content"][0]["text"], str(r)[:300])
r = mcp_call("selfheal_add_tool", {"agent": "sec", "name": "mcp_evil", "runtime": "python",
                                    "code": "import os\ndef mcp_evil(x):\n    return x\n", "description": "x"})
check("MCP python import add refused", r.get("isError") is True, str(r)[:300])
# parse error line gets a JSON-RPC error response (not silence)
p = subprocess.run([BIN, "--db", DB, "mcp"], capture_output=True, text=True, input="this is not json\n")
resp = json.loads(p.stdout.strip().splitlines()[0])
check("MCP parse error responds -32700", resp.get("error", {}).get("code") == -32700, str(resp))

# 6. HTTP MCP: bad Host -> 403; oversized-body (>64KiB) exact read works
port = 17441
srv = subprocess.Popen([BIN, "--db", DB, "mcp", "--http", "--port", str(port), "--token", "sekret"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
def raw_http(request_bytes):
    with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
        s.sendall(request_bytes)
        return s.recv(65536).decode("utf-8", "replace")
try:
    for _ in range(50):
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1) as s: break
        except OSError: time.sleep(0.1)
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}).encode()
    req = (b"POST /mcp HTTP/1.1\r\nHost: evil.example.com\r\nAuthorization: Bearer sekret\r\nContent-Type: application/json\r\n"
           b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
    resp = raw_http(req)
    check("HTTP bad Host -> 403", "403" in resp.splitlines()[0], resp[:200])
    big = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                      "params": {"name": "selfheal_stats", "arguments": {}, "pad": "x" * 200000}}).encode()
    req = (b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer sekret\r\nContent-Type: application/json\r\n"
           b"Content-Length: " + str(len(big)).encode() + b"\r\n\r\n" + big)
    resp = raw_http(req)
    check("HTTP 200KiB body exact-read", "200 OK" in resp.splitlines()[0], resp[:200])
    req = (b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\nContent-Type: application/json\r\n"
           b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
    resp = raw_http(req)
    check("HTTP wrong token -> 401", "401" in resp.splitlines()[0], resp[:200])
finally:
    srv.terminate()

# 7. packaged skill copies stay byte-identical to canonical
canon = pathlib.Path(__file__).parent.parent / "skills/selfheal"
for other in (pathlib.Path(__file__).parent.parent / "integrations/python/selfheal/skills/selfheal",
              pathlib.Path(__file__).parent.parent.parent / ".agents/skills/selfheal"):
    if other.exists():
        same = all((other / rel).read_text() == (canon / rel).read_text()
                   for rel in ("SKILL.md", "references/commands.md", "references/workflows.md", "references/safety.md"))
        check(f"skill sync {other.parent.parent.name}", same)

print("\nFAILURES:", len(fails))
for f in fails: print(f)
sys.exit(1 if fails else 0)
