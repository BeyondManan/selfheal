# selfheal

Harness-native self-healing agent toolkit: one Rust binary + an agent skill.
No API keys, no server, no Postgres/Chroma/Docker — the host agent (any of 50
supported harnesses/frameworks) is the LLM; this binary is the deterministic
hands: sandboxed tool execution, hash-chained logs, 3-strike detection,
surgical validated patches, verified repair, patch memory.

## Quick start

```sh
cargo build --release        # or: cargo install --path . 
./target/release/selfheal doctor --json
./target/release/selfheal init --seed
./target/release/selfheal run --agent demo --tool upper_text --args '{"text":"hi"}' --json
./target/release/selfheal schema --json     # full contract for agents
selfheal harness install --harness claude-code   # or: selfheal setup (all detected)
```

Agent skill: `skills/selfheal/SKILL.md` (repo root also carries `.agents/skills/selfheal/`;
embedded in the binary and installed into each harness by `harness install`).

## Heal loop

```sh
SH="./target/release/selfheal --db /tmp/sh.db"
$SH tool add --agent demo --name add_tool --file examples/tools/buggy_adder.py
$SH run --agent demo --tool add_tool --args '{"a":1,"b":2}'   # ×3 → exit 3 healing_required
$SH heal prompt --log 3 --json        # analysis + function + memory hits (your fix goes in a fenced block)
$SH heal propose --log 3 --patch-file fix.txt --apply --json  # AST/safety/signature gates + diff
$SH heal verify --patch 1 --json      # re-runs original args → VERIFIED or REJECTED+revert
```

## Features

- Sandboxed python/shell/builtin tools (subprocess, rlimits, timeout), hash-chained audit log.
- Per-bug fingerprint strikes; FTS5 patch memory (offline, deduped per bug).
- Auto-fix recipes, shadow A/B, signature-derived fuzz gates, analytics reports.
- DAG plans executed in parallel + persistent call cache (version-keyed).
- Git-native patch export (branch/diff/PR.md), watch mode, workspaces.
- Multi-agent orchestration: capabilities, blackboard, atomic kind-routed handoffs.
- 50 harnesses/frameworks: `harness install|detect|setup` (see docs/harnesses.md);
  MCP stdio+HTTP with prompts/resources; packaged Python/TS framework adapters
  in `integrations/` (LangGraph, CrewAI, Pydantic AI, OpenAI Agents, ADK, …).
- Agent-first: `--json` everywhere, NDJSON plan events, stable exit codes, `schema`.

## Layout

| Path | Role |
|---|---|
| `src/main.rs`, `src/cli.rs` | entry, JSON/human rendering, exit codes, clap defs |
| `src/app.rs` | command handlers + execution core |
| `src/store.rs` | SQLite (WAL), hash chain, FTS5 memory, cache, handoffs, board |
| `src/sandbox.rs` | subprocess sandbox, embedded Python runner/validator |
| `src/healer.rs` | analysis, fingerprinting, recipes, validation, diffs |
| `src/harness.rs`, `src/harnesses.json` | 50-harness registry + install generator |
| `src/mcp.rs` | MCP server (stdio + HTTP) |
| `skills/selfheal/` | canonical embedded skill |
| `integrations/` | Python/TS framework adapters |
| `examples/tools/`, `examples/frameworks/` | sample tools + framework snippets |
| `tests/` | e2e suites (core, features, harnesses, frameworks) |

## Limits

Python tools need `python3`; rlimits are Unix-only (timeout applies everywhere);
hash chain is tamper-evidence, not proof against DB writers. MIT.
