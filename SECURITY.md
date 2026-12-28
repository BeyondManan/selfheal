# Security Policy

## Threat Model & Sandbox Boundaries

`selfheal` executes user- and agent-authored tools in isolated subprocesses. Understand the exact trust boundaries before deploying:

| Layer | Guarantee | Notes |
|---|---|---|
| **Python AST Gate** | Blocks imports, dunder/private attribute traversal (`_`/`__`), `str.format`/`format_map` calls, class/global/decorator statements, top-level calls, and dangerous builtins (`exec`, `eval`, `compile`, `open`, `getattr`, `type`, `object`, `super`, etc.). | Enforced on `tool add`, `tool import`, `watch`, `heal propose` (raw patch *and* spliced result), and MCP `add_tool`. Also enforced for workspace `import`. |
| **Python Runtime Audit Hook** | `sys.addaudithook` blocks `import`, `open`, `os.*`, `subprocess.*`, `socket.*`, `ctypes.*`, `shutil.*`-style events after runner init. Tool results travel over a private result file, so `print()` cannot corrupt them. | Defense-in-depth; CPython itself is not a hard VM boundary against hostile C-level memory bugs. |
| **OS Resource Limits** | Unix `RLIMIT_CPU` (timeout+2s), `RLIMIT_AS` (512 MiB), `RLIMIT_FSIZE` (64 MiB), `RLIMIT_NOFILE` (256) + wall-clock timeout + process-group `SIGKILL`. | `RLIMIT_NPROC`/`RLIMIT_CORE` are deliberately omitted: on shared machines they break interpreter startup (per-uid thread counts; bisected). Windows enforces wall-clock timeout + Job Object tree teardown. |
| **OS Isolation (`--sandbox strict`)** | Linux: `bwrap` (ro system dirs, private tmp bind, `--unshare-net`). macOS: `sandbox-exec` profile denying network and writes outside the tool tmpdir. | Fails closed when the wrapper is unavailable. Basic mode (default) is rlimits+timeout only. Review tool code as code; use containers/microVMs for untrusted multi-tenant workloads. |
| **Shell Tools (`runtime=shell`)** | Scrubbed environment + private `0700` temp cwd + rlimits + timeout. | Full OS-user capabilities in basic mode. Patches apply only via CLI `--trust-shell`; MCP refuses shell adds/applies unless `SELFHEAL_ALLOW_SHELL=1`. |
| **HTTP MCP (`selfheal mcp --http`)** | Loopback bind, strict `Host` check, `Origin` rejected unless `--allow-origin` allowlisted, `Content-Type: application/json` required, constant-time bearer token (`--token`, `$SELFHEAL_MCP_TOKEN`, or `--token-file`), 1 MiB body cap, bounded concurrency. | No auto-generated token: harness MCP configs must authenticate deterministically. Never expose without TLS. |
| **Audit Log Hash Chain** | Tamper-evident SHA-256 chain (length-prefixed v2) over execution logs, anchored across prunes. | Detects accidental/external row edits; not proof against an attacker with write access to the SQLite file who recomputes the entire chain. |
| **Patch Memory (FTS5)** | Only VERIFIED patches are indexed as fixes. | PENDING/REJECTED proposals never surface as "similar past fixes". |

## Reporting a Vulnerability

Do **not** open a public GitHub issue for security vulnerabilities. Report privately via GitHub Security Advisories with reproduction steps and affected version. I aim to acknowledge reports within 48 hours and publish fixes within 7 days for critical issues.
