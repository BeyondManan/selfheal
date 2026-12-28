---
name: selfheal
description: Harness-native self-healing toolkit. Use when a managed tool fails repeatedly, to run tools sandboxed with an audit log, or to propose/verify surgical patches with patch-memory recall. Works via the `selfheal` Rust CLI or MCP tools in any harness; no API keys — the host agent is the LLM.
---

# selfheal

Deterministic toolkit; you (the agent) do all reasoning. State: one SQLite file (precedence: `--db` > `--workspace <dir>/.selfheal/selfheal.db` > `$SELFHEAL_DB` > `$SELFHEAL_WORKSPACE/…` > `~/.local/share/selfheal/selfheal.db`). Python tools need `python3`.

```sh
cargo install --path selfheal-rs   # or use target/release/selfheal
selfheal doctor --json             # health + hints; always pass --json, parse stdout
```

Exit codes: `0` ok · `1` tool/domain failure · `2` patch validation failed · `3` healing required (3 consecutive failures of the *same bug*) · `4` config/doctor failure.

## Rules

- Logs are hash-chained; strikes are per bug **fingerprint** (error type+template+offending line), not per tool.
- Never edit managed tool code directly — fixes go through `heal propose --apply` → `heal verify` (auto-reverts on failure).
- Python tools: one `def <name>(...)`, no imports, no `exec/eval/open/__import__`, restricted builtins only. Shell tools: JSON args on stdin, JSON/text on stdout. Builtins: `echo upper lower word_count sha256 slugify`.

## Core loop

```sh
selfheal agent create researcher --json
selfheal tool add --agent researcher --name T --desc "…" --file t.py --json   # or: tool import --agent A ./tools/ --recursive
selfheal run --agent researcher --tool T --args '{"x":1}' --thoughts "why" --json
selfheal plan --file plan.json    # NDJSON events; steps may carry id/depends_on (parallel DAG); cached by default (--no-cache to bypass)
```

## Healing loop (exit 3, or tool keeps failing)

```sh
selfheal heal prompt --log <id> --json        # surgical prompt + error analysis + patch-memory hits
# …write the corrected COMPLETE function in a ```python block…
selfheal heal propose --log <id> --patch-file fix.txt --json          # gates: syntax, dangerous patterns, signature preserved
selfheal heal propose --log <id> --patch-file fix.txt --apply --json  # stores PENDING patch, bumps tool version
selfheal heal verify --patch <id> --json     # re-runs original failing args (fingerprint-matched log); VERIFIED or REJECTED+revert
```

Shortcut first: `heal auto-fix --log <id> [--apply]` (5 deterministic recipes: `heal recipes`).

## Advanced (one line each; details in references/ or `selfheal schema --json`)

| Need | Command |
|---|---|
| Deduped bug list | `bugs list` / `bugs get <fp-prefix>` |
| Analytics | `report [--out r.html]` — failure/flake/verify rates, mean time-to-heal |
| Pre-apply regression check | `heal shadow --patch <id>` (old vs new over recorded inputs) |
| Signature-derived tests | `heal fuzz --tool T [--patch-file f]`; gate with `heal verify --fuzz N` |
| Git-ready patch | `heal git-export --patch <id> --repo <dir> [--commit]` |
| Live tool files | `watch --agent A <dir> [--once]` |
| Multi-agent coordination | `agent create --capabilities …`, `board post\|list`, `handoff add\|claim [--kind K]\|done` |
| Install into a harness (50) | `harness install --harness <id>`, `harness detect`, `setup`, `harness doctor\|uninstall` |
| Agent frameworks (12 SDKs) | packaged adapters in `integrations/python/selfheal/` + `integrations/typescript/` |
| Remote MCP | `selfheal mcp --http --port 7337 [--token …]` (stdio default; prompts+resources included) |
| Audit / move workspace | `log chain`, `export --out ws.json` / `import ws.json` |

MCP tool names mirror the CLI (`selfheal_run_tool`, `selfheal_heal_prompt`, …).

## References

- `references/commands.md` — every command/flag, compact.
- `references/workflows.md` — heal / plan / orchestration recipes.
- `references/safety.md` — sandbox + validation gates.
- `selfheal schema --json` — full machine-readable contract (types, events, exit codes).
