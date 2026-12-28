# Changelog

## 1.1.0

Security-hardening release:

- Sandbox: Python audit-hook containment, private result channel, `str.format`
  traversal blocked, exclusive 0700 temp dirs, drain-thread output caps,
  process-group kill, opt-in `--sandbox strict` (bwrap/sandbox-exec, fail-closed).
- Validation: raw patch source gated alongside spliced output; tool-import size
  caps; shell patches require CLI `--trust-shell`; MCP refuses shell unless
  `SELFHEAL_ALLOW_SHELL=1`.
- Store: transactional hash-chained logging, VERIFIED-only patch memory,
  bounded call cache, FTS cleanup on prune, handoff claim leases,
  `verified_at` patch stamping, DB permission hardening.
- MCP/HTTP: spec error codes, required-field schemas, parse-error responses,
  Content-Type/Origin enforcement, case-insensitive bearer auth, token file support.
- Harness installs: atomic config writes, JSONC tolerance, bounded TOML/YAML
  spans, `--global` path leak prevention, exact-name uninstall.
- Packaging: unified 1.1.0 versions, `scripts/check-sync.py`, TypeScript build
  (`dist/index.js` + declarations), CI workflows, Rust security probes.

## 1.0.0

Initial Rust rewrite: CLI + MCP toolkit, 50-harness support, 12 framework adapters.
