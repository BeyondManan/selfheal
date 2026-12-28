# Contributing

```sh
cargo build --release
python3 tests/e2e.py && python3 tests/features_e2e.py && python3 tests/harness_e2e.py
python3 tests/frameworks_e2e.py && python3 tests/security_e2e.py
cargo test
python3 scripts/check-sync.py ./target/release/selfheal
```

- Skill mirrors (`skills/selfheal`, `.agents/skills/selfheal`,
  `integrations/python/selfheal/skills/selfheal`) must stay byte-identical;
  edit the canonical copy under `skills/selfheal/` only, then run check-sync.
- Keep docs lean: detail belongs behind `selfheal schema --json`.
- New security-relevant behavior needs a probe in `tests/security_e2e.py`
  (and `tests/security.rs` where it fits cargo test).
