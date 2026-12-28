//! Multi-harness support: a registry of 50 agent harnesses/frameworks
//! (`harnesses.json`) plus a generator that materialises selfheal into each
//! one — Agent Skill copy, MCP registration (merged into the harness's own
//! config format), rules snippet, slash command, and healer subagent.
//! One canonical skill (`skills/selfheal/`, embedded in the binary); the
//! generator is the only thing that knows per-harness paths/formats.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SKILL_FILES: &[(&str, &str)] = &[
    ("SKILL.md", include_str!("../skills/selfheal/SKILL.md")),
    ("references/commands.md", include_str!("../skills/selfheal/references/commands.md")),
    ("references/workflows.md", include_str!("../skills/selfheal/references/workflows.md")),
    ("references/safety.md", include_str!("../skills/selfheal/references/safety.md")),
];

#[derive(Debug, Clone, Deserialize)]
pub struct McpCfg { pub path: String, pub fmt: String, pub key: String }

#[derive(Debug, Clone, Deserialize)]
pub struct Harness {
    pub id: String, pub name: String, pub cat: String, pub tier: i64,
    #[serde(default)] pub bin: Vec<String>,
    #[serde(default)] pub detect: Vec<String>,
    #[serde(default)] pub skills: Vec<String>,
    pub mcp: Option<McpCfg>,
    #[serde(default)] pub rules: Vec<String>,
    #[serde(default)] pub cmds: Option<BTreeMap<String, String>>,
    pub agent: Option<String>,
    pub example: Option<String>,
    #[serde(default)] pub notes: String,
}

pub fn registry() -> Result<Vec<Harness>> {
    let raw = include_str!("harnesses.json");
    Ok(serde_json::from_str(raw).context("parse harness registry")?)
}
pub fn by_id(id: &str) -> Result<Harness> {
    registry()?.into_iter().find(|h| h.id == id || h.name.to_lowercase().replace(' ', "-") == id)
        .with_context(|| format!("unknown harness '{id}' (try: selfheal harness list)"))
}

pub fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HOME") { return PathBuf::from(h); }
    PathBuf::from(".")
}

/// Atomic config write: temp file in same dir + rename (no torn files on crash).
fn atomic_write(path: &Path, content: &str) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    let parent = path.parent().unwrap_or(Path::new("."));
    let tmp = parent.join(format!(".selfheal-tmp-{}-{}", std::process::id(), CTR.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Parse JSON, tolerating JSONC comments/trailing commas (comments are lost on
/// rewrite; the original is preserved by backup_once beforehand).
fn parse_json_maybe_jsonc(text: &str, path: &Path) -> Result<Value> {
    match serde_json::from_str(text) {
        Ok(v) => Ok(v),
        Err(_) => {
            let stripped = strip_trailing_commas(&strip_json_comments(text));
            serde_json::from_str(&stripped)
                .with_context(|| format!("parse existing {} (also tried JSONC)", path.display()))
        }
    }
}
fn strip_json_comments(text: &str) -> String {
    let cs: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_str = false;
    while i < cs.len() {
        let c = cs[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < cs.len() { out.push(cs[i + 1]); i += 2; continue; }
            if c == '"' { in_str = false; }
            i += 1; continue;
        }
        if c == '"' { in_str = true; out.push(c); i += 1; continue; }
        if c == '/' && i + 1 < cs.len() && cs[i + 1] == '/' {
            while i < cs.len() && cs[i] != '\n' { i += 1; }
            continue;
        }
        if c == '/' && i + 1 < cs.len() && cs[i + 1] == '*' {
            i += 2;
            while i + 1 < cs.len() && !(cs[i] == '*' && cs[i + 1] == '/') { i += 1; }
            i = (i + 2).min(cs.len());
            out.push(' ');
            continue;
        }
        out.push(c); i += 1;
    }
    out
}
fn strip_trailing_commas(text: &str) -> String {
    let cs: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_str = false;
    for i in 0..cs.len() {
        let c = cs[i];
        if in_str {
            out.push(c);
            if c == '\\' { continue; }
            if c == '"' { in_str = false; }
            continue;
        }
        if c == '"' { in_str = true; out.push(c); continue; }
        if c == ',' {
            let mut j = i + 1;
            while j < cs.len() && cs[j].is_whitespace() { j += 1; }
            if j < cs.len() && (cs[j] == ']' || cs[j] == '}') { continue; }
        }
        out.push(c);
    }
    out
}

/// True when path lives under $HOME but outside the project (a global leak in project mode).
fn is_global_leak(path: &Path, project: &Path) -> bool {
    path.starts_with(&home_dir()) && !path.starts_with(project)
}

fn expand(spec: &str, project: &Path) -> PathBuf {
    if let Some(rest) = spec.strip_prefix("{p:") {
        project.join(rest.trim_end_matches('}'))
    } else if let Some(rest) = spec.strip_prefix("{g:") {
        let r = rest.trim_end_matches('}');
        if let Some(x) = r.strip_prefix("~/") { home_dir().join(x) } else { PathBuf::from(r) }
    } else if let Some(x) = spec.strip_prefix("~/") {
        home_dir().join(x)
    } else if Path::new(spec).is_absolute() {
        PathBuf::from(spec)
    } else {
        project.join(spec)
    }
}
fn in_path(bin: &str) -> bool {
    if bin.contains('/') { return Path::new(bin).exists(); }
    std::env::var_os("PATH").map(|paths| std::env::split_paths(&paths)
        .any(|p| p.join(bin).exists())).unwrap_or(false)
}

#[derive(Debug, Serialize, Clone)]
pub struct Detection { pub id: String, pub name: String, pub detected: bool, pub reasons: Vec<String> }

pub fn detect(project: &Path) -> Vec<Detection> {
    registry().unwrap_or_default().iter().map(|h| {
        let mut reasons = vec![];
        for b in &h.bin { if in_path(b) { reasons.push(format!("binary:{b}")); } }
        for d in &h.detect {
            let p = expand(d, project);
            if p.exists() { reasons.push(format!("path:{}", p.display())); }
        }
        Detection { id: h.id.clone(), name: h.name.clone(), detected: !reasons.is_empty(), reasons }
    }).collect()
}

fn selfheal_bin() -> String {
    std::env::current_exe().map(|p| p.display().to_string())
        .unwrap_or_else(|_| "selfheal".into())
}
fn backup_once(path: &Path) {
    let bak = path.with_extension(format!("{}.selfheal.bak",
        path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()));
    let bak = if path.extension().is_none() {
        PathBuf::from(format!("{}.selfheal.bak", path.display()))
    } else { bak };
    if path.exists() && !bak.exists() { let _ = std::fs::copy(path, &bak); }
}

const RULES_MARKER_BEGIN: &str = "<!-- selfheal:begin -->";
const RULES_MARKER_END: &str = "<!-- selfheal:end -->";

fn rules_snippet() -> String {
    format!("{RULES_MARKER_BEGIN}\n## selfheal (self-healing tools)\n\nManaged tools must be run/healed through the `selfheal` CLI or MCP tools, never edited behind its back: run → on 3rd consecutive failure `heal prompt --log <id>` → `heal propose --apply` → `heal verify`. See the selfheal skill (SKILL.md) in this repo / skill directories.\n{RULES_MARKER_END}\n")
}

pub(crate) fn append_rules_block(path: &Path, dry_run: bool) -> Result<bool> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.contains(RULES_MARKER_BEGIN) { return Ok(false); }
    if dry_run { return Ok(true); }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    backup_once(path);
    let sep = if existing.is_empty() || existing.ends_with('\n') { "" } else { "\n" };
    atomic_write(path, &format!("{existing}{sep}{}", rules_snippet()))?;
    Ok(true)
}
fn remove_rules_block(path: &Path) -> Result<bool> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let Some(b) = existing.find(RULES_MARKER_BEGIN) else { return Ok(false) };
    let Some(e) = existing[b..].find(RULES_MARKER_END) else { return Ok(false) };
    let end = b + e + RULES_MARKER_END.len();
    let mut rest = format!("{}{}", &existing[..b], &existing[end..]);
    while rest.contains("\n\n\n") { rest = rest.replace("\n\n\n", "\n\n"); }
    atomic_write(path, &(rest.trim_end().to_string() + "\n"))?;
    Ok(true)
}

fn toml_basic_string(s: &str) -> String {
    // JSON string escaping is a subset of TOML basic strings for our inputs.
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}
fn yaml_scalar(s: &str) -> String {
    let safe = !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'+'));
    if safe { s.to_string() } else { serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()) }
}
/// Refuse writes whose existing path components include a symlink under `root`.
fn ensure_contained(path: &Path, root: &Path) -> Result<()> {
    let Ok(rel) = path.strip_prefix(root) else { return Ok(()) };
    let mut cur = root.to_path_buf();
    for part in rel.components() {
        cur.push(part.as_os_str());
        if let Ok(md) = std::fs::symlink_metadata(&cur) {
            if md.file_type().is_symlink() {
                anyhow::bail!("refusing to write through symlinked path component {}", cur.display());
            }
        }
    }
    Ok(())
}
fn contained_root(path: &Path, project: &Path) -> PathBuf {
    let home = home_dir();
    if path.starts_with(project) { project.to_path_buf() }
    else if path.starts_with(&home) { home }
    else { project.to_path_buf() }
}

fn mcp_entry(fmt: &str, key: &str, bin: &str, db_env: Option<&str>) -> Value {
    match fmt {
        "opencode" => json!({"type": "local", "command": [bin, "mcp"],
                             "environment": db_env.map(|d| json!({"SELFHEAL_DB": d})).unwrap_or(json!({}))}),
        "zed" => json!({"source": "custom",
                        "command": {"path": bin, "args": ["mcp"], "env": db_env.map(|d| json!({"SELFHEAL_DB": d})).unwrap_or(json!({}))}}),
        "amp" => json!({"name": "selfheal", "command": bin, "args": ["mcp"]}),
        "crush" => json!({"type": "stdio", "command": bin, "args": ["mcp"], "disabled": false}),
        _ => {
            let mut e = json!({"command": bin, "args": ["mcp"]});
            if let Some(d) = db_env {
                e.as_object_mut().unwrap().insert("env".into(), json!({"SELFHEAL_DB": d}));
            }
            let _ = key;
            e
        }
    }
}

fn install_mcp_json(path: &Path, fmt: &str, key: &str, bin: &str, db_env: Option<&str>, dry_run: bool) -> Result<bool> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut doc: Value = if text.trim().is_empty() { json!({}) } else {
        parse_json_maybe_jsonc(&text, path)?
    };
    if !doc.is_object() { bail!("{}: top-level is not a JSON object; refusing to merge", path.display()); }
    let root = doc.as_object_mut().unwrap();
    if fmt == "amp" {
        let arr = root.entry(key).or_insert_with(|| json!([]));
        if !arr.is_array() { bail!("{}: {key} is not a list", path.display()); }
        let list = arr.as_array_mut().unwrap();
        if list.iter().any(|e| e.get("name").and_then(|v| v.as_str()) == Some("selfheal")) { return Ok(false); }
        if dry_run { return Ok(true); }
        list.push(mcp_entry(fmt, key, bin, db_env));
    } else {
        let entry = root.entry(key).or_insert_with(|| json!({}));
        if !entry.is_object() { bail!("{}: {key} is not an object", path.display()); }
        if entry.get("selfheal").is_some() { return Ok(false); }
        if dry_run { return Ok(true); }
        entry.as_object_mut().unwrap().insert("selfheal".into(), mcp_entry(fmt, key, bin, db_env));
    }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    backup_once(path);
    atomic_write(path, &(serde_json::to_string_pretty(&doc)? + "\n"))?;
    Ok(true)
}

const TOML_MARKER: &str = "# selfheal (managed by `selfheal harness install`)";
const TOML_END: &str = "# --- selfheal end ---";
fn install_mcp_toml(path: &Path, bin: &str, dry_run: bool) -> Result<bool> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.contains("[mcp_servers.selfheal]") { return Ok(false); }
    if dry_run { return Ok(true); }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    backup_once(path);
    let sep = if existing.is_empty() || existing.ends_with('\n') { "\n" } else { "\n\n" };
    atomic_write(path, &format!("{existing}{sep}{TOML_MARKER}\n[mcp_servers.selfheal]\ncommand = {}\nargs = [\"mcp\"]\n{TOML_END}\n", toml_basic_string(bin)))?;
    Ok(true)
}

const YAML_BEGIN: &str = "# --- selfheal begin ---";
const YAML_END: &str = "# --- selfheal end ---";
fn install_mcp_yaml(path: &Path, key: &str, bin: &str, dry_run: bool) -> Result<bool> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.contains(YAML_BEGIN) { return Ok(false); }
    if dry_run { return Ok(true); }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    backup_once(path);
    let bin_s = yaml_scalar(bin);
    // Entry lines per style, without markers (added below).
    let (list_entry, map_entry): (Vec<String>, Vec<String>) = if key == "mcpServers" {
        (vec!["  - name: selfheal".into(), format!("    command: {bin_s}"), "    args: [\"mcp\"]".into()],
         vec!["  selfheal:".into(), format!("    command: {bin_s}"), "    args: [\"mcp\"]".into()])
    } else if key == "extensions" {
        (vec!["  - name: selfheal".into(), "    type: stdio".into(), format!("    cmd: {bin_s}"), "    args: [\"mcp\"]".into(), "    enabled: true".into()],
         vec!["  selfheal:".into(), "    type: stdio".into(), format!("    cmd: {bin_s}"), "    args: [\"mcp\"]".into(), "    enabled: true".into()])
    } else {
        (vec![format!("  - name: selfheal"), format!("    command: {bin_s}"), "    args: [\"mcp\"]".into()],
         vec!["  selfheal:".into(), format!("    command: {bin_s}"), "    args: [\"mcp\"]".into()])
    };
    // Existing top-level key? Merge under it instead of duplicating the key.
    let lines: Vec<&str> = existing.lines().collect();
    let key_line = lines.iter().position(|l| {
        !l.starts_with(' ') && !l.starts_with('\t') && !l.trim_start().starts_with('#')
            && l.split(':').next().map(|k| k.trim()) == Some(key)
    });
    if let Some(ki) = key_line {
        let inline = lines[ki].splitn(2, ':').nth(1).map(|v| v.trim()).unwrap_or("");
        if !inline.is_empty() && inline != "|" && inline != ">" {
            anyhow::bail!("{key} in {} uses an inline value; refusing YAML merge (edit manually)", path.display());
        }
        // Section end: next top-level non-comment key (or document end).
        let mut sec_end = lines.len();
        let mut is_list = false;
        let mut seen_entry = false;
        for j in (ki + 1)..lines.len() {
            let l = lines[j];
            if l.trim().is_empty() || l.trim_start().starts_with('#') { continue; }
            if !l.starts_with(' ') && !l.starts_with('\t') { sec_end = j; break; }
            if !seen_entry { is_list = l.trim_start().starts_with("- "); seen_entry = true; }
        }
        let entry = if is_list { &list_entry } else { &map_entry };
        let mut out: Vec<String> = lines[..sec_end].iter().map(|s| s.to_string()).collect();
        out.push(YAML_BEGIN.to_string());
        out.extend(entry.iter().cloned());
        out.push(YAML_END.to_string());
        out.extend(lines[sec_end..].iter().map(|s| s.to_string()));
        atomic_write(path, &(out.join("\n") + "\n"))?;
        return Ok(true);
    }
    let block = if key == "mcpServers" {
        format!("{YAML_BEGIN}\nmcpServers:\n  - name: selfheal\n    command: {bin_s}\n    args: [\"mcp\"]\n{YAML_END}\n")
    } else if key == "extensions" {
        format!("{YAML_BEGIN}\nextensions:\n  selfheal:\n    type: stdio\n    cmd: {bin_s}\n    args: [\"mcp\"]\n    enabled: true\n{YAML_END}\n")
    } else {
        format!("{YAML_BEGIN}\n{key}:\n  selfheal:\n    command: {bin_s}\n    args: [\"mcp\"]\n{YAML_END}\n")
    };
    let sep = if existing.is_empty() || existing.ends_with('\n') { "" } else { "\n" };
    atomic_write(path, &format!("{existing}{sep}{block}"))?;
    Ok(true)
}

fn uninstall_mcp(path: &Path, fmt: &str, key: &str) -> Result<bool> {
    match fmt {
        "toml" => {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if let Some(pos) = text.find(TOML_MARKER) {
                // Remove only our bounded span; fall back to next-section/EOF for legacy installs.
                let end = match text[pos..].find(TOML_END) {
                    Some(e) => {
                        let mut end = pos + e + TOML_END.len();
                        if text[end..].starts_with('\n') { end += 1; }
                        end
                    }
                    None => text[pos..].find("\n[").map(|n| pos + n + 1).unwrap_or(text.len()),
                };
                let mut rest = format!("{}{}", &text[..pos], &text[end..]);
                while rest.contains("\n\n\n") { rest = rest.replace("\n\n\n", "\n\n"); }
                atomic_write(path, &rest)?;
                return Ok(true);
            }
            Ok(false)
        }
        "yaml" => {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if let (Some(b), Some(e)) = (text.find(YAML_BEGIN), text.find(YAML_END)) {
                let end = e + YAML_END.len();
                let mut rest = format!("{}{}", &text[..b], &text[end..]);
                while rest.contains("\n\n\n") { rest = rest.replace("\n\n\n", "\n\n"); }
                atomic_write(path, &rest)?;
                return Ok(true);
            }
            Ok(false)
        }
        _ => {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if text.trim().is_empty() { return Ok(false); }
            let mut doc: Value = parse_json_maybe_jsonc(&text, path)?;
            let removed = if fmt == "amp" {
                if let Some(list) = doc.get_mut(key).and_then(|v| v.as_array_mut()) {
                    let before = list.len();
                    list.retain(|e| e.get("name").and_then(|v| v.as_str()) != Some("selfheal"));
                    list.len() != before
                } else { false }
            } else if let Some(obj) = doc.get_mut(key).and_then(|v| v.as_object_mut()) {
                obj.remove("selfheal").is_some()
            } else { false };
            if removed {
                // Collapse file back to {}-ish pretty JSON (leave file in place).
                atomic_write(path, &(serde_json::to_string_pretty(&doc)? + "\n"))?;
            }
            Ok(removed)
        }
    }
}

fn command_files(dir_fmt: &str) -> Vec<(String, String)> {
    // (filename, content) for the slash-command surface.
    let md = "# selfheal heal\n\nUse the selfheal skill and CLI to run and heal this project's tools:\n\n1. `selfheal doctor --json`, then `selfheal run`/`plan` for the task.\n2. On a 3rd consecutive failure (exit 3): `heal prompt --log <id>`, write the fix, `heal propose --apply`, `heal verify`.\n3. Try `heal auto-fix --log <id>` first for common errors.\n";
    match dir_fmt {
        "toml" => vec![("selfheal-heal.toml".into(),
            format!("description = \"Run/heal project tools with selfheal\"\nprompt = \"\"\"{md}\"\"\"\n"))],
        "prompt" => vec![("selfheal-heal.prompt.md".into(),
            format!("---\ndescription: Run/heal project tools with selfheal\nmode: agent\n---\n{md}"))],
        _ => vec![("selfheal-heal.md".into(), md.to_string()), ("selfheal-report.md".into(),
            "# selfheal report\n\nRun `selfheal report --json` (or `--out report.html`) and summarise per-tool failure rates, flaky inputs, and patch verify rates.\n".into())],
    }
}

fn subagent_content() -> String {
    "---\nname: selfheal-healer\ndescription: Fixes failing self-managed tools through selfheal (prompt -> patch -> verify). Use when a tool hits 3 consecutive failures.\ntools: Bash, Read, Edit\n---\n\nYou are the selfheal healer subagent. For a failed log id:\n1. Run `selfheal heal prompt --log <id> --json` and follow the returned system/user prompt exactly (surgical fix, complete function in a fenced block, no imports, signature preserved).\n2. Try `selfheal heal auto-fix --log <id>` first; use its patch only if your own analysis agrees.\n3. `selfheal heal propose --log <id> --patch-file <file> --apply --json`, then `selfheal heal verify --patch <id> --json`.\n4. Report VERIFIED/REJECTED with the patch id and diff summary. Never edit tool code without propose+verify.\n".into()
}

pub struct InstallOpts<'a> {
    pub project: &'a Path,
    pub db_path: Option<String>, // set SELFHEAL_DB env in MCP entries when Some
    pub global: bool,
    pub dry_run: bool,
}

fn skill_targets(h: &Harness, project: &Path, global: bool) -> Vec<PathBuf> {
    let want_p = !global;
    let mut out: Vec<PathBuf> = h.skills.iter()
        .filter(|s| {
            let is_global = s.starts_with("{g:") || s.starts_with("~/");
            is_global == global || (want_p && !is_global)
        })
        .map(|s| expand(s, project).join("selfheal"))
        .collect();
    if out.is_empty() {
        out.push(if global { home_dir().join(".agents/skills/selfheal") }
                 else { project.join(".agents/skills/selfheal") });
    }
    out
}

pub(crate) fn write_skill(dir: &Path, dry_run: bool) -> Result<bool> {
    // Already up to date?
    let skill_md = dir.join("SKILL.md");
    let current = std::fs::read_to_string(&skill_md).unwrap_or_default();
    let wf = SKILL_FILES.iter().all(|(rel, content)| {
        std::fs::read_to_string(dir.join(rel)).map(|c| c == *content).unwrap_or(false)
    });
    if wf && !current.is_empty() { return Ok(false); }
    if dry_run { return Ok(true); }
    for (rel, content) in SKILL_FILES {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() { std::fs::create_dir_all(parent)?; }
        atomic_write(&p, content)?;
    }
    Ok(true)
}

/// Install into one harness. Returns a JSON report of actions.
pub fn install_one(h: &Harness, opts: &InstallOpts) -> Result<Value> {
    let bin = selfheal_bin();
    let mut actions: Vec<Value> = vec![];
    macro_rules! push {
        ($kind:expr, $path:expr, $changed:expr) => {
            actions.push(json!({"kind": $kind, "path": $path.display().to_string(), "changed": $changed}))
        };
    }
    // skill copies
    for dir in skill_targets(h, opts.project, opts.global) {
        ensure_contained(&dir, &contained_root(&dir, opts.project))?;
        let changed = write_skill(&dir, opts.dry_run)?;
        push!("skill", &dir, changed);
    }
    // MCP registration
    if let Some(mcp) = &h.mcp {
        let path = expand(&mcp.path, opts.project);
        if !opts.global && is_global_leak(&path, opts.project) {
            actions.push(json!({"kind": "mcp", "path": path.display().to_string(), "changed": false,
                                "skipped": "global path (pass --global to install here)"}));
            return Ok(json!({"harness": h.id, "actions": actions}));
        }
        ensure_contained(&path, &contained_root(&path, opts.project))?;
        let changed = match mcp.fmt.as_str() {
            "toml" => install_mcp_toml(&path, &bin, opts.dry_run)?,
            "yaml" => install_mcp_yaml(&path, &mcp.key, &bin, opts.dry_run)?,
            _ => install_mcp_json(&path, &mcp.fmt, &mcp.key, &bin, opts.db_path.as_deref(), opts.dry_run)?,
        };
        push!("mcp", &path, changed);
    }
    // rules snippets
    for r in &h.rules {
        let path = expand(r, opts.project);
        if !opts.global && is_global_leak(&path, opts.project) {
            actions.push(json!({"kind": "rules", "path": path.display().to_string(), "changed": false,
                                "skipped": "global path (pass --global to install here)"}));
            continue;
        }
        ensure_contained(&path, &contained_root(&path, opts.project))?;
        let changed = append_rules_block(&path, opts.dry_run)?;
        push!("rules", &path, changed);
    }
    // slash commands
    if let Some(cmds) = &h.cmds {
        for (dir_s, fmt) in cmds {
            let dir = expand(dir_s, opts.project);
            if !opts.global && is_global_leak(&dir, opts.project) {
                actions.push(json!({"kind": "command", "path": dir.display().to_string(), "changed": false,
                                    "skipped": "global path (pass --global to install here)"}));
                continue;
            }
            for (fname, content) in command_files(fmt) {
                let p = dir.join(&fname);
                let changed = std::fs::read_to_string(&p).map(|c| c != content).unwrap_or(true);
                if changed && !opts.dry_run {
                    std::fs::create_dir_all(&dir)?;
                    backup_once(&p);
                    atomic_write(&p, &content)?;
                }
                push!("command", &p, changed);
            }
        }
    }
    // healer subagent
    if let Some(agent) = &h.agent {
        let p = expand(agent, opts.project);
        let content = subagent_content();
        let changed = std::fs::read_to_string(&p).map(|c| c != content).unwrap_or(true);
        if changed && !opts.dry_run {
            if let Some(parent) = p.parent() { std::fs::create_dir_all(parent)?; }
            backup_once(&p);
            atomic_write(&p, &content)?;
        }
        push!("subagent", &p, changed);
    }
    // framework example (SDK rows)
    if let Some(ex) = &h.example {
        let content = framework_example(&h.id, ex);
        if let Some(content) = content {
            let ext = if ex.ends_with(".ts") { "ts" } else { "py" };
            let p = opts.project.join("selfheal-examples").join(format!("selfheal-{}.{}", h.id, ext));
            let changed = std::fs::read_to_string(&p).map(|c| c != content).unwrap_or(true);
            if changed && !opts.dry_run {
                std::fs::create_dir_all(p.parent().unwrap())?;
                atomic_write(&p, &content)?;
            }
            push!("framework-example", &p, changed);
        }
    }
    Ok(json!({"harness": h.id, "name": h.name, "tier": h.tier, "actions": actions}))
}

pub fn uninstall_one(h: &Harness, project: &Path, global: bool) -> Result<Value> {
    let mut removed: Vec<Value> = vec![];
    for dir in skill_targets(h, project, global) {
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
            removed.push(json!({"kind": "skill", "path": dir.display().to_string()}));
        }
    }
    if let Some(mcp) = &h.mcp {
        let path = expand(&mcp.path, project);
        if path.exists() && uninstall_mcp(&path, &mcp.fmt, &mcp.key)? {
            removed.push(json!({"kind": "mcp", "path": path.display().to_string()}));
        }
    }
    for r in &h.rules {
        let path = expand(r, project);
        if path.exists() && remove_rules_block(&path)? {
            removed.push(json!({"kind": "rules", "path": path.display().to_string()}));
        }
    }
    if let Some(cmds) = &h.cmds {
        for dir_s in cmds.keys() {
            let dir = expand(dir_s, project);
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.file_name().map(|n| { let n = n.to_string_lossy(); n.starts_with("selfheal-heal.") || n.starts_with("selfheal-report.") }).unwrap_or(false) && p.is_file() {
                        std::fs::remove_file(&p)?;
                        removed.push(json!({"kind": "command", "path": p.display().to_string()}));
                    }
                }
            }
        }
    }
    if let Some(agent) = &h.agent {
        let p = expand(agent, project);
        if p.exists() { std::fs::remove_file(&p)?; removed.push(json!({"kind": "subagent", "path": p.display().to_string()})); }
    }
    if let Some(ex) = &h.example {
        let ext = if ex.ends_with(".ts") { "ts" } else { "py" };
        let p = project.join("selfheal-examples").join(format!("selfheal-{}.{}", h.id, ext));
        if p.exists() { std::fs::remove_file(&p)?; removed.push(json!({"kind": "framework-example", "path": p.display().to_string()})); }
    }
    Ok(json!({"harness": h.id, "removed": removed}))
}

fn mcp_registered(path: &Path, fmt: &str, key: &str) -> bool {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    match fmt {
        "toml" => text.contains("[mcp_servers.selfheal]"),
        "yaml" => text.contains(YAML_BEGIN),
        _ => {
            let Ok(doc) = serde_json::from_str::<Value>(&text) else { return false };
            if fmt == "amp" {
                doc.get(key).and_then(|v| v.as_array()).map(|a| a.iter()
                    .any(|e| e.get("name").and_then(|x| x.as_str()) == Some("selfheal"))).unwrap_or(false)
            } else {
                doc.get(key).and_then(|v| v.get("selfheal")).is_some()
            }
        }
    }
}

pub fn doctor_one(h: &Harness, project: &Path, global: bool) -> Value {
    let skill_dirs = skill_targets(h, project, global);
    let skill_ok = skill_dirs.iter().any(|d| d.join("SKILL.md").exists());
    let (mcp_ok, mcp_path) = match &h.mcp {
        Some(m) => { let p = expand(&m.path, project); (mcp_registered(&p, &m.fmt, &m.key), p.display().to_string()) }
        None => (false, String::new()),
    };
    let rules_ok = h.rules.iter().any(|r| {
        std::fs::read_to_string(expand(r, project)).map(|c| c.contains(RULES_MARKER_BEGIN)).unwrap_or(false)
    });
    json!({"harness": h.id, "name": h.name, "tier": h.tier, "cat": h.cat,
           "skill_installed": skill_ok, "mcp_registered": if h.mcp.is_some() { json!(mcp_ok) } else { Value::Null },
           "mcp_path": mcp_path, "rules_installed": rules_ok, "notes": h.notes})
}

/// OpenCode-style HTTP skill catalog index (see `harness catalog`).
pub fn catalog() -> Value {
    let files: Vec<Value> = SKILL_FILES.iter().map(|(rel, _)| json!(format!("selfheal/{rel}"))).collect();
    json!({"name": "selfheal", "version": env!("CARGO_PKG_VERSION"),
           "skills": [{"name": "selfheal", "version": env!("CARGO_PKG_VERSION"), "files": files}]})
}

pub fn matrix_markdown() -> Result<String> {
    let reg = registry()?;
    let mut s = String::from("# Harness support matrix\n\nGenerated from the embedded registry (`src/harnesses.json`). Install any row with `selfheal harness install --harness <id>` (or `setup` for all detected). Tiers: 1 = native skills+MCP, 2 = MCP/rules, 3 = CLI fallback, sdk = framework example.\n\n| Harness | Category | Tier | Skill | MCP | Rules | Commands | Subagent |\n|---|---|---|---|---|---|---|---|\n");
    for h in &reg {
        let y = |b: bool| if b { "yes" } else { "—" };
        s.push_str(&format!("| {} (`{}`) | {} | {} | {} | {} | {} | {} | {} |\n",
            h.name, h.id, h.cat, h.tier, y(!h.skills.is_empty()), y(h.mcp.is_some()),
            y(!h.rules.is_empty()), y(h.cmds.is_some()), y(h.agent.is_some())));
    }
    Ok(s)
}

fn framework_example(id: &str, _file: &str) -> Option<String> {
    let s: &str = match id {
        "deep-agents" => include_str!("../examples/frameworks/deep_agents.py"),
        "autogen" => include_str!("../examples/frameworks/autogen.py"),
        "crewai" => include_str!("../examples/frameworks/crewai.py"),
        "langgraph" => include_str!("../examples/frameworks/langgraph.py"),
        "openai-agents-sdk" => include_str!("../examples/frameworks/openai_agents.py"),
        "claude-agent-sdk" => include_str!("../examples/frameworks/claude_agent_sdk.py"),
        "google-adk" => include_str!("../examples/frameworks/google_adk.py"),
        "semantic-kernel" => include_str!("../examples/frameworks/semantic_kernel.py"),
        "pydantic-ai" => include_str!("../examples/frameworks/pydantic_ai.py"),
        "agno" => include_str!("../examples/frameworks/agno.py"),
        "mastra" => include_str!("../examples/frameworks/mastra.ts"),
        "llamaindex-workflows" => include_str!("../examples/frameworks/llamaindex.py"),
        _ => return None,
    };
    Some(s.to_string())
}
