# selfheal workflows

## A. Heal a tool

```sh
selfheal heal prompt --log <failed_id> --json          # analysis + function + memory hits
# write corrected function (fenced ```python) to fix.txt — or try: heal auto-fix --log <id> --apply
selfheal heal propose --log <id> --patch-file fix.txt --json            # dry-run gates+diff
selfheal heal propose --log <id> --patch-file fix.txt --apply --json    # PENDING patch
selfheal heal verify --patch <patch_id> --json                          # VERIFIED, or REJECTED+auto-revert
```

Patch rejected (exit 2)? Read `checks[]`: syntax/dangerous/signature — fix the patch, not the tool. After ~3 failed heal cycles, escalate to the user with both diffs.

## B. Run a task as a plan

```json
{"agent":"researcher","prompt":"…","steps":[
 {"id":"s1","tool":"analyze_sentiment","args":{"text":"…"},"thoughts":"why"},
 {"id":"s2","tool":"word_count","args":{"text":"…"},"depends_on":["s1"]}]}
```
`selfheal plan --file plan.json` → NDJSON events; halts only at 3-strike `healing_required`. Replan between plans from the events.

## C. Bulk-import existing tools

`selfheal tool import --agent A ./tools/ --recursive --json` — one tool per top-level `def` (whole file as code) / per `.sh`. Imported Python runs under restricted builtins: no imports inside tool code.

## D. Recall before reinventing

`selfheal memory "<error type/message words>" --json` — `heal prompt` already injects top-3 hits; search manually for new symptoms.

## E. Orchestrate agents (frameworks/swarm)

```sh
selfheal agent create planner --capabilities planning
selfheal agent create healer-1 --capabilities healing,verify
selfheal board post --author planner --topic plan --body "heal add_tool log #42"
selfheal handoff add --from planner --to healer-1 --kind heal --log 42 --payload '{"reason":"3 strikes"}'
selfheal handoff claim healer-1 --kind heal        # atomic, kind-filtered
# …healer works workflow A… then: handoff done <id>; board post … "patch #7 VERIFIED"
```

Whole-plan handoff: `--payload @plan.json` with `--kind plan`.

## F. Harnesses & frameworks

- Coding harnesses (50): `selfheal harness detect --json` → `harness install --harness <id> --json` (merge-safe, `--dry-run`, `harness uninstall` restores) — or `selfheal setup --json` for everything detected.
- Agent frameworks (LangGraph, CrewAI, Pydantic AI, …): use `integrations/python/selfheal/` adapters (MCP native where available, CLI-core tools otherwise); Mastra/TS: `integrations/typescript/selfheal.ts`.
- Move a workspace: `export --out ws.json` → `import ws.json`.

## G. Audit

`doctor`, `log chain` (hash-chain recompute), `heal list --status PENDING`, `stats`/`report` (healing quality).
