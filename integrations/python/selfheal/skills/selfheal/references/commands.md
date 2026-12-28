# selfheal commands (compact)

Globals: `--db <path>`, `--workspace <dir>`, `--json|-j`, `--sandbox auto|basic|strict` (strict = bwrap/sandbox-exec when available, fail-closed). Errors with `--json`: `{"error":…}` on stdout.
Exit: `0` ok · `1` domain failure · `2` validation · `3` healing required · `4` config.
Full type/event schema: `selfheal schema --json` (read once per session if needed).

## Setup/health
- `doctor [--deep]` → `{healthy,checks{python,db,log_chain{checked,broken,deep}},hints[]}` (full chain recompute only with `--deep`; `log chain` always deep) · `init [--seed]` · `stats` · `schema`

## Agents & tools
- `agent create <name> [--prompt|--prompt-file f] [--model label] [--capabilities a,b]` · `list|get <id|name>|update|delete`
- `tool add --agent A --name N [--desc] (--file f|-|--code SRC) [--runtime python|shell|builtin]`
- `tool list --agent A` (summaries+params) · `tool get <id|name> [--agent A]` (full code) · `tool import --agent A <dir> [--recursive]` (one tool per top-level def/.sh)
- `tool test` = `run` · `tool delete <id>` · `tool history [--tool id]`

## Execution
- `run --agent A --tool T [--args JSON|@file|-] [--thoughts] [--prompt] [--timeout 10] [--cache]` → ExecutionLog `{id,status,strikes,fingerprint,input_hash,output,error,code_snapshot,duration_ms,hash,…}`; exit 3 at strike 3.
- `plan --file plan.json|- [--no-cache]` → NDJSON events (`plan_start/tool_call/tool_result|tool_error/healing_required/final`). Plan: `{"agent","prompt","steps":[{"tool","args","thoughts","id"?,"depends_on"?}]}`; DAG levels run in parallel; successes cached (tool+version+args key) unless `--no-cache`. Cache: `run --cache` opts in; `verify` never caches.

## Heal
- `heal analyze (--log <id>|--traceback-file f [--code-file f])` → `{analysis{error_type,error_message,line_number,function_name,context_lines},failing_function}`
- `heal prompt --log <id>` → `{system_prompt,user_prompt,error_analysis,tool,log_id,memory_hits}`
- `heal propose (--log id|--tool T [--agent A]) --patch-file f|- [--apply] [--whole] [--trust-shell]` (shell patches need `--trust-shell`) → `{validated,mode:surgical|whole-file,format,checks[],diff,diff_stats,applied,patch_id?}`. Gates: ast syntax · dangerous patterns · defines function · signature preserved. Prose-only input rejected (exit 2).
- `heal verify --patch <id> [--args JSON] [--fuzz N]` → `{status:VERIFIED|REJECTED,retry_log_id,…}`; reruns fingerprint-matched triggering log's args; REJECTED auto-reverts. `--fuzz N`: old-pass/new-fail generated cases also reject.
- `heal auto-fix --log <id> [--apply]` → first validating recipe fix `{recipe,explanation,diff,checks,applied,patch_id?}`; `heal recipes` lists: concat-str-strip, arith-coerce, none-guard, zero-division-guard, keyerror-get.
- `heal shadow (--patch id|--log id/--tool T --patch-file f)` → old-vs-new over recorded inputs `{agree,changed,regressions[],improvements[]}` (exit 1 if regressions).
- `heal fuzz --tool T [--agent A] [--patch-file f] [--cases 24]` → signature-derived cases, sandbox-run; regressions vs current code listed (exit 1).
- `heal git-export --patch <id> --repo <dir> [--commit]` → branch + `.selfheal/patches/patch-<id>/{tool.<py|sh|txt>,tool.orig.<ext>,patch.diff,PR.md}` + `{branch,commit,pr_markdown}`.
- `heal revert --patch <id>` · `heal list [--tool] [--status PENDING|VERIFIED|REJECTED]`

## Logs, bugs, memory, report
- `log list [--agent] [--status] [--limit] [--offset]` · `log get <id>` · `log chain` (recompute hash chain) · `log prune --keep N`
- `bugs list [--agent]` → deduped `{fingerprint,tool,error_type,count,first/last_seen,latest_log_id,resolved}` · `bugs get <prefix>`
- `memory "<error text>" [--limit]` → FTS5/BM25 hits over past failures+fixes (deduped per fingerprint)
- `report [--agent] [--html|--out f.html|f.json]` → per-tool `{runs,failure_rate,fingerprints,flaky_inputs,patches_verified/rejected,verify_rate}` + healing/time-to-heal summary

## Orchestration & harnesses
- `board post --author A --topic T --body B [--log id]` · `board list [--topic]`
- `handoff add --from A --to B|* [--kind task] [--payload JSON|@file|-] [--log id]` · `handoff list` · `handoff claim <agent> [--kind K]` (atomic) · `handoff done <id> [--status DONE|FAILED]`
- `harness list|detect|install [--harness <id>|all] [--global] [--dry-run]|uninstall|doctor|catalog|matrix` — 50-harness registry; installs are merge-safe with `.selfheal.bak` backups
- `setup [--global] [--dry-run]` — detect + install detected + doctor
- `hook <claude-code|cursor|…>` — stdin harness-event JSON → surfaces fresh-failure healing guidance
- `workspace show|init <dir>` · `--workspace <dir>` pins db to `<dir>/.selfheal/selfheal.db`
- `export [--out f]` / `import <f>` — whole workspace JSON (agents+tools)
- `mcp [--http --port 7337 --token T]` — stdio default; HTTP `POST /mcp`, `GET /health`; tools+prompts (`selfheal_heal`)+resources (`selfheal://report|bugs|stats`)
- `completions <bash|zsh|fish|powershell>`

Runtimes: python = `def <name>(…)` + restricted builtins, no imports · shell = JSON stdin/stdout · builtin = `echo|upper|lower|word_count|sha256|slugify`.
