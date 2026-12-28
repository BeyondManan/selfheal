#!/usr/bin/env python3
"""CI guard: enforces version parity, skill mirror parity, and harness matrix sync."""
from __future__ import annotations

import hashlib
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILL_RELS = [
    "SKILL.md",
    "references/commands.md",
    "references/safety.md",
    "references/workflows.md",
]
SKILL_DIRS = [
    ROOT / "skills/selfheal",
    ROOT / ".agents/skills/selfheal",
    ROOT / "integrations/python/selfheal/skills/selfheal",
]


def sha256(p: pathlib.Path) -> str:
    return hashlib.sha256(p.read_bytes()).hexdigest()


def check_versions() -> list[str]:
    errs: list[str] = []
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    m_cargo = re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.M)
    py = (ROOT / "integrations/python/pyproject.toml").read_text(encoding="utf-8")
    m_py = re.search(r'^version\s*=\s*"([^"]+)"', py, re.M)
    ts_ver = json.loads((ROOT / "integrations/typescript/package.json").read_text(encoding="utf-8"))["version"]

    v_cargo = m_cargo.group(1) if m_cargo else "MISSING"
    v_py = m_py.group(1) if m_py else "MISSING"
    if len({v_cargo, v_py, ts_ver}) != 1:
        errs.append(f"Version mismatch: Cargo.toml={v_cargo}, pyproject.toml={v_py}, package.json={ts_ver}")
    return errs


def check_skills() -> list[str]:
    errs: list[str] = []
    canonical = SKILL_DIRS[0]
    for rel in SKILL_RELS:
        base = canonical / rel
        if not base.exists():
            errs.append(f"Missing canonical skill file: {base}")
            continue
        base_hash = sha256(base)
        for mirror in SKILL_DIRS[1:]:
            target = mirror / rel
            if not target.exists():
                errs.append(f"Missing mirror skill file: {target}")
            elif sha256(target) != base_hash:
                errs.append(f"Skill drift detected: {target.relative_to(ROOT)} != {base.relative_to(ROOT)}")
    return errs


def check_matrix(binary: pathlib.Path | None) -> list[str]:
    if not binary or not binary.exists():
        return []
    out = subprocess.check_output([str(binary), "harness", "matrix"], text=True)
    doc = (ROOT / "docs/harnesses.md").read_text(encoding="utf-8")
    if out != doc:
        return ["docs/harnesses.md is out of sync with `selfheal harness matrix`"]
    return []


def main() -> int:
    binary = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else None
    errors = check_versions() + check_skills() + check_matrix(binary)
    if errors:
        for e in errors:
            print(f"ERROR: {e}", file=sys.stderr)
        return 1
    print("OK: versions, skills, and harness matrix are in sync.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())