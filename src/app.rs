//! Command handlers + shared execution core. Every handler returns
//! (JSON value, human summary, exit code); `main` renders per --json.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::cli::*;
use crate::healer;
use crate::model::*;
use crate::sandbox;
use crate::store::{now_iso, sha256_hex, Store};

pub struct Out(pub Value, pub String, pub i32);
fn ok(v: Value, h: impl Into<String>) -> Out { Out(v, h.into(), exit::OK) }

pub fn read_maybe_stdin(spec: &str) -> Result<String> {
    if spec == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    } else {
        Ok(std::fs::read_to_string(spec).with_context(|| format!("read {spec}"))?)
    }
}
fn parse_args_spec(spec: &str) -> Result<Value> {
    let text = if let Some(f) = spec.strip_prefix('@') {
        std::fs::read_to_string(f).with_context(|| format!("read {f}"))?
    } else if spec == "-" {
        read_maybe_stdin(spec)?
    } else { spec.to_string() };
    serde_json::from_str(&text).with_context(|| format!("invalid args JSON: {text}"))
}
fn agent_or_err(st: &Store, who: &str) -> Result<Agent> {
    st.resolve_agent(who)?.with_context(|| format!("agent '{who}' not found (try: selfheal agent list)"))
}
fn tool_or_err(st: &Store, agent: Option<&str>, who: &str) -> Result<Tool> {
    let aid = match agent { Some(a) => Some(agent_or_err(st, a)?.id), None => None };
    st.resolve_tool(aid, who)?.with_context(|| format!("tool '{who}' not found"))
}
fn tool_summary(st: &Store, t: &Tool) -> Value {
    let params = if t.runtime == Runtime::Python {
        let p = healer::naive_params(&t.code, &t.name);
        if p.is_empty() { vec![] } else { p }
    } else { vec![] };
    let _ = st;
    json!(ToolSummary { id: t.id, agent_id: t.agent_id, name: t.name.clone(),
        description: t.description.clone(), runtime: t.runtime, version: t.version,
        healing_attempts: t.healing_attempts, code_hash: t.code_hash.clone(), params })
}

/// Execute one tool call: sandbox run, strike tracking, hash-chained log,
/// events. Event kinds mirror the original SSE protocol.
#[allow(clippy::too_many_arguments)]
pub fn execute_tool(st: &Store, agent: &Agent, tool: &Tool, args: &Value,
                    thoughts: Option<String>, prompt: Option<String>, timeout: u64,
                    events: &mut Vec<Event>) -> (ExecutionLog, bool) {
    execute_tool_opts(st, agent, tool, args, thoughts, prompt, timeout, events, false)
}

#[allow(clippy::too_many_arguments)]
pub fn execute_tool_opts(st: &Store, agent: &Agent, tool: &Tool, args: &Value,
                    thoughts: Option<String>, prompt: Option<String>, timeout: u64,
                    events: &mut Vec<Event>, use_cache: bool) -> (ExecutionLog, bool) {
    events.push(Event::new("tool_call", json!({"tool": tool.name, "tool_id": tool.id, "args": args})));
    if let Some(t) = &thoughts { if !t.is_empty() {
        events.push(Event::new("thought", json!({"text": t})));
    }}
    let args_str = args.to_string();
    let cache_key = sha256_hex(&format!("{}|{}|{}|{}", tool.id, tool.version, tool.code_hash, args_str));
    if use_cache {
        if let Ok(Some(cached)) = st.cache_get(&cache_key) {
            let mut log = ExecutionLog {
                id: 0, agent_id: agent.id, tool_id: Some(tool.id), tool_name: tool.name.clone(),
                input: args.clone(), output: cached.clone(), error: None,
                code_snapshot: tool.code.clone(), thoughts, prompt,
                status: "CACHED".into(), strikes: 0, duration_ms: 0.0, exit_code: 0,
                created_at: now_iso(), hash: String::new(),
                fingerprint: String::new(), input_hash: sha256_hex(&args_str),
            };
            if let Err(e) = st.log_execution(&mut log) {
                events.push(Event::new("tool_error", json!({"tool": tool.name, "error": format!("log write failed: {e:#}")})));
                return (log, false);
            }
            events.push(Event::new("tool_result", json!({"tool": tool.name, "result": cached,
                "log_id": log.id, "duration_ms": 0.0, "cached": true})));
            return (log, true);
        }
    }
    let out = sandbox::run_tool(tool.runtime, &tool.name, &tool.code, args, timeout);
    // Strikes track the *same bug* (fingerprint), not just the tool: a
    // different error starts a fresh count, a success resets it.
    let fp = if out.ok { String::new() } else {
        healer::fingerprint(&tool.name, out.error.as_deref().unwrap_or(""), &tool.code) };
    let strikes = if out.ok { 0 } else {
        st.consecutive_failures_fp(tool.id, &fp).unwrap_or(0) + 1 };
    let mut log = ExecutionLog {
        id: 0, agent_id: agent.id, tool_id: Some(tool.id), tool_name: tool.name.clone(),
        input: args.clone(), output: if out.ok { out.output.clone() } else { Value::Null },
        error: out.error.clone(), code_snapshot: tool.code.clone(),
        thoughts, prompt,
        status: if out.ok { "SUCCESS" } else { "FAILED" }.into(),
        strikes, duration_ms: out.duration_ms, exit_code: out.exit_code,
        created_at: now_iso(), hash: String::new(),
        fingerprint: fp.clone(), input_hash: sha256_hex(&args_str),
    };
    if let Err(e) = st.log_execution(&mut log) {
        events.push(Event::new("tool_error", json!({"tool": tool.name, "error": format!("log write failed: {e:#}")})));
        return (log, false);
    }
    if out.ok {
        if use_cache { let _ = st.cache_put(&cache_key, tool.id, tool.version, &out.output); }
        events.push(Event::new("tool_result", json!({"tool": tool.name, "result": out.output, "log_id": log.id, "duration_ms": out.duration_ms})));
    } else {
        events.push(Event::new("tool_error", json!({"tool": tool.name, "error": out.error, "strike": strikes, "log_id": log.id, "fingerprint": fp})));
        if strikes >= FAILURE_THRESHOLD {
            events.push(Event::new("healing_required", json!({
                "tool": tool.name, "tool_id": tool.id, "agent_id": agent.id,
                "strikes": strikes, "error": out.error, "log_id": log.id, "fingerprint": fp,
                "hint": format!("selfheal heal prompt --log {}", log.id)})));
        }
    }
    let ok = out.ok;
    (log, ok)
}

pub fn dispatch(cli: &Cli, st: &Store) -> Result<Out> {
    match &cli.cmd {
        Cmd::Doctor { deep } => doctor(st, cli.db.as_deref(), *deep),
        Cmd::Init { seed } => init(st, *seed),
        Cmd::Agent(c) => agent_cmd(st, c),
        Cmd::Tool(c) => tool_cmd(st, c),
        Cmd::Run { agent, tool, args, thoughts, prompt, timeout, cache } => {
            let a = agent_or_err(st, agent)?;
            let t = tool_or_err(st, Some(agent), tool)?;
            if !t.is_active { bail!("tool '{}' is inactive", t.name); }
            let mut ev = vec![];
            let (log, ok) = execute_tool_opts(st, &a, &t, &parse_args_spec(args)?,
                opt_str(thoughts), opt_str(prompt), *timeout, &mut ev, *cache);
            let code = if ok { exit::OK } else if log.strikes >= FAILURE_THRESHOLD { exit::HEALING_REQUIRED } else { exit::DOMAIN_FAIL };
            Ok(Out(json!(log), if ok { format!("{} OK (log #{}, {:.1}ms)", t.name, log.id, log.duration_ms) }
                   else { format!("{} FAILED strike {} (log #{})", t.name, log.strikes, log.id) }, code))
        }
        Cmd::Plan { file, timeout, no_cache } => plan_run(st, file, *timeout, !*no_cache),
        Cmd::Heal(c) => heal_cmd(st, c),
        Cmd::Log(c) => log_cmd(st, c),
        Cmd::Memory { query, limit } => {
            let hits = st.search_memory(query, *limit)?;
            Ok(ok(json!({"query": query, "hits": hits}),
               format!("{} memory hit(s)", hits.len())))
        }
        Cmd::Stats => { let s = st.stats()?; Ok(ok(s.clone(), format!("{s}"))) }
        Cmd::Schema => schema(st),
        Cmd::Export { out } => export_ws(st, out.as_deref()),
        Cmd::Import { file } => import_ws(st, file),
        Cmd::Bugs(c) => bugs_cmd(st, c),
        Cmd::Report { agent, html, out } => report_cmd(st, agent.as_deref(), *html, out.as_deref()),
        Cmd::Watch { agent, dir, recursive, interval_ms, once } =>
            watch_cmd(st, agent, dir, *recursive, *interval_ms, *once),
        Cmd::Handoff(c) => handoff_cmd(st, c),
        Cmd::Workspace(c) => workspace_cmd(st, cli, c),
        Cmd::Board(c) => board_cmd(st, c),
        Cmd::Mcp { .. } => unreachable!("mcp handled in main"),
        Cmd::Harness(c) => harness_cmd(st, cli, c),
        Cmd::Setup { global, dry_run } => setup_cmd(st, cli, *global, *dry_run),
        Cmd::Hook { harness } => hook_cmd(st, harness),
        Cmd::Completions { shell } => completions(shell),
    }
}
fn opt_str(s: &str) -> Option<String> { if s.is_empty() { None } else { Some(s.to_string()) } }

pub fn doctor_value(st: &Store, deep: bool) -> Result<Value> {
    let out = doctor_inner(st, None, deep)?;
    Ok(out.0)
}

fn doctor(st: &Store, db_arg: Option<&Path>, deep: bool) -> Result<Out> {
    doctor_inner(st, db_arg, deep)
}

fn doctor_inner(st: &Store, db_arg: Option<&Path>, deep: bool) -> Result<Out> {
    let py = sandbox::python_bin();
    let py_ver = py.as_ref().and_then(|p| {
        let o = std::process::Command::new(p).arg("--version").output().ok()?;
        let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
        Some(if v.is_empty() { String::from_utf8_lossy(&o.stderr).trim().to_string() } else { v })
    });
    let sh = Path::new("/bin/sh").exists();
    let path = st.path.clone().unwrap_or_else(|| crate::store::db_path(db_arg));
    let stats = st.stats().unwrap_or(Value::Null);
    let (chain_checked, chain_broken) = if deep { st.verify_chain().unwrap_or((0, -1)) } else { (0, 0) };
    let checks = json!({
        "binary": env!("CARGO_PKG_VERSION"), "db_path": path.display().to_string(),
        "db_exists": path.exists(), "python": py_ver, "python_bin": py, "sh": sh,
        "stats": stats, "log_chain": {"checked": chain_checked, "broken": chain_broken, "deep": deep},
    });
    let mut hints = vec![];
    if py.is_none() { hints.push("install python3 or set SELFHEAL_PYTHON (needed for python tools)"); }
    if !path.exists() { hints.push("run: selfheal init"); }
    if chain_broken > 0 { hints.push("log hash-chain broken — investigate execution_logs"); }
    let healthy = py.is_some() && chain_broken == 0;
    Ok(Out(json!({"healthy": healthy, "checks": checks, "hints": hints}),
           if healthy { "healthy".into() } else { format!("issues: {}", hints.join("; ")) },
           if healthy { exit::OK } else { exit::CONFIG_FAIL }))
}

fn init(st: &Store, seed: bool) -> Result<Out> {
    let mut seeded: Vec<String> = vec![];
    if seed {
        if st.get_agent_by_name("demo").ok().flatten().is_none() {
            let a = st.create_agent("demo",
                "You are a demo agent with two healthy tools. Prefer tools over guessing.", "")?;
            st.create_tool(a.id, "upper_text", "Uppercase text", Runtime::Python,
                "def upper_text(text: str) -> str:\n    return text.upper()\n")?;
            st.create_tool(a.id, "word_count", "Count words in text (shell)", Runtime::Shell,
                "python3 -c \"import json,sys; a=json.load(sys.stdin); print(json.dumps({'count': len(a.get('text','').split())}))\"\n")?;
            seeded = vec!["agent:demo".into(), "tool:upper_text".into(), "tool:word_count".into()];
        }
    }
    Ok(ok(json!({"initialized": true, "seeded": seeded, "stats": st.stats()?}),
          "database initialized"))
}

fn agent_cmd(st: &Store, c: &AgentCmd) -> Result<Out> {
    match c {
        AgentCmd::Create { name, prompt, prompt_file, model, capabilities } => {
            let p = match prompt_file {
                Some(f) => std::fs::read_to_string(f).with_context(|| format!("read {}", f.display()))?,
                None => prompt.clone(),
            };
            let a = st.create_agent_full(name, &p, model, capabilities)?;
            Ok(ok(json!(a), format!("agent '{}' created (id={})", a.name, a.id)))
        }
        AgentCmd::List => {
            let list = st.list_agents()?;
            let v: Vec<Value> = list.iter().map(|a| json!(a)).collect();
            Ok(ok(json!(v), format!("{} agent(s)", list.len())))
        }
        AgentCmd::Get { who } => {
            let a = agent_or_err(st, who)?;
            let tools: Vec<Value> = st.list_tools(a.id)?.iter().map(|t| tool_summary(st, t)).collect();
            Ok(ok(json!({"agent": a, "tools": tools}), format!("agent '{}'", a.name)))
        }
        AgentCmd::Update { who, prompt, prompt_file, model, capabilities } => {
            let a = agent_or_err(st, who)?;
            let p = match prompt_file {
                Some(f) => Some(std::fs::read_to_string(f).with_context(|| format!("read {}", f.display()))?),
                None => prompt.clone(),
            };
            let upd = st.update_agent(a.id, p.as_deref(), model.as_deref(), capabilities.as_deref())?
                .with_context(|| "agent vanished")?;
            Ok(ok(json!(upd), format!("agent '{}' updated", upd.name)))
        }
        AgentCmd::Delete { who } => {
            let a = agent_or_err(st, who)?;
            st.delete_agent(a.id)?;
            Ok(ok(json!({"deleted": a.id}), format!("agent '{}' deleted", a.name)))
        }
    }
}

fn import_walk(dir: &Path, recursive: bool, acc: &mut Vec<PathBuf>) -> Result<()> {
    let root = dir.canonicalize().with_context(|| format!("read dir {}", dir.display()))?;
    fn walk(root: &Path, dir: &Path, recursive: bool, acc: &mut Vec<PathBuf>) -> Result<()> {
        for e in std::fs::read_dir(dir).with_context(|| format!("read dir {}", dir.display()))? {
            let e = e?;
            let ft = e.file_type()?;
            if ft.is_symlink() { continue; } // never follow symlinked files/dirs (containment)
            let p = e.path();
            if ft.is_dir() {
                if recursive {
                    let canon = p.canonicalize().unwrap_or_default();
                    if canon.starts_with(root) { walk(root, &p, recursive, acc)?; }
                }
            } else if p.extension().map(|x| x == "py" || x == "sh").unwrap_or(false)
                && p.file_name().map(|n| n != "__init__.py").unwrap_or(true) {
                acc.push(p);
            }
        }
        Ok(())
    }
    walk(&root, dir, recursive, acc)
}

fn tool_cmd(st: &Store, c: &ToolCmd) -> Result<Out> {
    match c {
        ToolCmd::Add { agent, name, desc, file, code, runtime } => {
            let a = agent_or_err(st, agent)?;
            let src = match (file, code) {
                (Some(f), _) => read_maybe_stdin(f)?,
                (None, Some(c)) => c.clone(),
                (None, None) => bail!("provide --file or --code"),
            };
            if src.len() > sandbox::MAX_CODE_BYTES { bail!("code exceeds {} bytes", sandbox::MAX_CODE_BYTES); }
            let rt = Runtime::parse(runtime)?;
            if rt == Runtime::Python && healer::function_range(&src, name).is_none() {
                bail!("python tool code must define `def {name}(...)`");
            }
            let t = st.create_tool(a.id, name, desc, rt, &src)?;
            Ok(ok(json!(t), format!("tool '{}' v{} added", t.name, t.version)))
        }
        ToolCmd::List { agent } => {
            let a = agent_or_err(st, agent)?;
            let list: Vec<Value> = st.list_tools(a.id)?.iter().map(|t| tool_summary(st, t)).collect();
            Ok(ok(json!(list), format!("{} tool(s)", list.len())))
        }
        ToolCmd::Get { who, agent } => {
            let t = tool_or_err(st, agent.as_deref(), who)?;
            Ok(ok(json!(t), format!("{} v{} ({})", t.name, t.version, t.runtime.as_str())))
        }
        ToolCmd::Import { agent, dir, recursive } => {
            let a = agent_or_err(st, agent)?;
            let mut files = vec![]; import_walk(dir, *recursive, &mut files)?;
            files.sort();
            let mut created = vec![]; let mut skipped = vec![];
            for f in files {
                let src = match std::fs::read_to_string(&f) { Ok(s) => s, Err(e) => { skipped.push(format!("{}: {e}", f.display())); continue; } };
                if src.len() > sandbox::MAX_CODE_BYTES {
                    skipped.push(format!("{}: code exceeds {} bytes", f.display(), sandbox::MAX_CODE_BYTES));
                    continue;
                }
                if f.extension().map(|x| x == "sh").unwrap_or(false) {
                    let name = f.file_stem().unwrap().to_string_lossy().into_owned();
                    match st.create_tool(a.id, &name, &format!("imported from {}", f.display()), Runtime::Shell, &src) {
                        Ok(t) => created.push(json!({"name": t.name, "id": t.id, "runtime": "shell"})),
                        Err(e) => skipped.push(format!("{} '{name}': {e:#}", f.display())),
                    }
                    continue;
                }
                // One tool per top-level def in the file (original importer semantics).
                let mut found_any = false;
                for line in src.lines() {
                    let t = line.trim_start();
                    let Some(rest) = t.strip_prefix("def ") else { continue };
                    let Some(name) = rest.split('(').next() else { continue };
                    let name = name.trim();
                    if name.is_empty() || line.starts_with(' ') || line.starts_with('\t') { continue; }
                    found_any = true;
                    let desc = src.lines().find(|l| l.trim().starts_with("\"\"\"") || l.trim().starts_with("'''"))
                        .map(|l| l.trim().trim_matches('"').trim_matches('\'').to_string())
                        .unwrap_or_else(|| format!("imported from {}", f.display()));
                    match st.create_tool(a.id, name, &desc, Runtime::Python, &src) {
                        Ok(tool) => created.push(json!({"name": tool.name, "id": tool.id, "runtime": "python"})),
                        Err(e) => skipped.push(format!("{} '{name}': {e:#}", f.display())),
                    }
                }
                if !found_any { skipped.push(format!("{}: no top-level defs", f.display())); }
            }
            Ok(ok(json!({"created": created, "skipped": skipped}),
                  format!("imported {} tool(s), skipped {}", created.len(), skipped.len())))
        }
        ToolCmd::Test { agent, tool, args, timeout } => {
            let a = agent_or_err(st, agent)?;
            let t = tool_or_err(st, Some(agent), tool)?;
            let mut ev = vec![];
            let (log, ok) = execute_tool(st, &a, &t, &parse_args_spec(args)?, None, None, *timeout, &mut ev);
            let code = if ok { exit::OK } else if log.strikes >= FAILURE_THRESHOLD { exit::HEALING_REQUIRED } else { exit::DOMAIN_FAIL };
            Ok(Out(json!({"ok": ok, "log": log, "events": ev}), if ok { "test passed".into() } else { "test failed".into() }, code))
        }
        ToolCmd::Delete { id } => {
            let existed = st.delete_tool(*id)?;
            if !existed { bail!("tool id {id} not found"); }
            Ok(ok(json!({"deleted": id}), format!("tool {id} deleted")))
        }
        ToolCmd::History { tool, limit } => {
            let patches = st.list_patches(*tool, None, *limit, 0)?;
            let v: Vec<Value> = patches.iter().map(|p| json!(p)).collect();
            Ok(ok(json!(v), format!("{} patch(es)", patches.len())))
        }
    }
}

fn plan_run(st: &Store, file: &str, timeout: u64, use_cache: bool) -> Result<Out> {
    let text = read_maybe_stdin(file)?;
    let plan: Plan = serde_json::from_str(&text).context("invalid plan JSON (want {agent,prompt,steps:[{tool,args,thoughts,id,depends_on}]})")?;
    if plan.steps.is_empty() { bail!("plan has no steps"); }
    if plan.steps.len() > MAX_TURNS { bail!("plan has {} steps, max {MAX_TURNS}", plan.steps.len()); }
    let agent = agent_or_err(st, &plan.agent)?;
    let is_dag = plan.steps.iter().any(|s| s.id.is_some() || !s.depends_on.is_empty());
    let mut events: Vec<Event> = vec![];
    events.push(Event::new("plan_start", json!({"agent": agent.name, "steps": plan.steps.len(), "dag": is_dag, "cache": use_cache})));
    let (mut succeeded, mut failed, mut halted) = (0i32, 0i32, false);
    if !is_dag {
        for step in &plan.steps {
            let tool = match st.get_tool_by_name(agent.id, &step.tool) {
                Ok(Some(t)) => t,
                _ => { failed += 1;
                    events.push(Event::new("tool_error", json!({"tool": step.tool, "error": format!("unknown tool '{}'", step.tool)})));
                    continue; }
            };
            let (log, ok) = execute_tool_opts(st, &agent, &tool, &step.args, step.thoughts.clone(),
                                              opt_str(&plan.prompt), timeout, &mut events, use_cache);
            if ok { succeeded += 1; } else { failed += 1;
                if log.strikes >= FAILURE_THRESHOLD { halted = true; break; } }
        }
    } else {
        // DAG mode: validate + levelise first (pure), then execute level by level.
        // Steps whose dependencies failed/skipped are skipped (event emitted).
        use std::collections::{HashMap, HashSet};
        let mut idx_by_id: HashMap<&str, usize> = HashMap::new();
        for (i, s) in plan.steps.iter().enumerate() {
            let id = s.id.as_deref().with_context(|| "DAG steps need an 'id' on every step")?;
            if idx_by_id.insert(id, i).is_some() { bail!("duplicate step id '{id}'"); }
        }
        for s in &plan.steps { for d in &s.depends_on {
            if !idx_by_id.contains_key(d.as_str()) { bail!("step {} depends on unknown id '{d}'", s.id.as_deref().unwrap_or("?")); } } }
        let mut levels: Vec<Vec<usize>> = vec![];
        let mut placed: HashSet<usize> = HashSet::new();
        while placed.len() < plan.steps.len() {
            let level: Vec<usize> = (0..plan.steps.len())
                .filter(|&i| !placed.contains(&i)
                    && plan.steps[i].depends_on.iter().all(|d| placed.contains(&idx_by_id[d.as_str()])))
                .collect();
            if level.is_empty() { bail!("plan dependency cycle detected (nothing executed)"); }
            for &i in &level { placed.insert(i); }
            levels.push(level);
        }
        let mut ok_ids: HashSet<usize> = HashSet::new();
        for level in &levels {
            if halted { break; }
            let runnable: Vec<usize> = level.iter().cloned()
                .filter(|&i| plan.steps[i].depends_on.iter().all(|d| ok_ids.contains(&idx_by_id[d.as_str()])))
                .collect();
            let mut by_idx: HashMap<usize, (Vec<Event>, bool, bool)> = HashMap::new();
            if runnable.len() > 1 {
                if let Some(db_path) = st.path.clone() {
                    let agent_c = agent.clone(); let prompt_c = plan.prompt.clone();
                    let steps_c: Vec<(usize, PlanStep)> = runnable.iter().map(|&i| (i, plan.steps[i].clone())).collect();
                    let outs: Vec<(usize, Vec<Event>, bool, bool)> = std::thread::scope(|scope| {
                        let mut handles = vec![];
                        for (idx, step) in &steps_c {
                            let dbp = db_path.clone(); let ag = agent_c.clone(); let pr = prompt_c.clone();
                            let idx = *idx;
                            handles.push(scope.spawn(move || -> (usize, Vec<Event>, bool, bool) {
                                let mut ev: Vec<Event> = vec![];
                                let store2 = match Store::open(&dbp) { Ok(s) => s, Err(_) =>
                                    return (idx, vec![Event::new("tool_error", json!({"tool": step.tool, "error": "db reopen failed"}))], false, false) };
                                let tool = match store2.get_tool_by_name(ag.id, &step.tool) {
                                    Ok(Some(t)) => t,
                                    _ => return (idx, vec![Event::new("tool_error", json!({"tool": step.tool, "error": format!("unknown tool '{}'", step.tool)}))], false, false) };
                                let (log, ok) = execute_tool_opts(&store2, &ag, &tool, &step.args,
                                    step.thoughts.clone(), opt_str(&pr), timeout, &mut ev, use_cache);
                                (idx, ev, ok, log.strikes >= FAILURE_THRESHOLD)
                            }));
                        }
                        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| {
                            (usize::MAX, vec![Event::new("tool_error", json!({"error": "step panicked"}))], false, false)
                        })).collect()
                    });
                    for (idx, ev, ok, sh) in outs {
                        if idx != usize::MAX { by_idx.insert(idx, (ev, ok, sh)); }
                    }
                } else {
                    for &i in &runnable { by_idx.insert(i, run_one_step(st, &agent, &plan, &plan.steps[i], timeout, use_cache)); }
                }
            } else {
                for &i in &runnable { by_idx.insert(i, run_one_step(st, &agent, &plan, &plan.steps[i], timeout, use_cache)); }
            }
            for &i in level {
                match by_idx.remove(&i) {
                    Some((ev, ok, strike_halt)) => {
                        events.extend(ev);
                        if ok { succeeded += 1; ok_ids.insert(i); }
                        else { failed += 1; if strike_halt { halted = true; } }
                    }
                    None => {
                        failed += 1;
                        events.push(Event::new("tool_error", json!({"tool": plan.steps[i].tool, "step": plan.steps[i].id,
                            "error": "skipped: dependency failed or was skipped", "skipped": true})));
                    }
                }
            }
        }
    }
    let kind = if halted { "healing_required" } else { "final" };
    events.push(Event::new(kind, json!({"succeeded": succeeded, "failed": failed, "halted": halted})));
    for e in &events { println!("{}", serde_json::to_string(e)?); }
    let code = if halted { exit::HEALING_REQUIRED } else if failed > 0 { exit::DOMAIN_FAIL } else { exit::OK };
    Ok(Out(json!({"events": events.len(), "succeeded": succeeded, "failed": failed, "halted": halted, "dag": is_dag}),
           format!("plan: {succeeded} ok, {failed} failed{}", if halted { " — healing required" } else { "" }), code))
}

fn run_one_step(st: &Store, agent: &Agent, plan: &Plan, step: &PlanStep, timeout: u64, use_cache: bool)
    -> (Vec<Event>, bool, bool) {
    let mut ev: Vec<Event> = vec![];
    let tool = match st.get_tool_by_name(agent.id, &step.tool) {
        Ok(Some(t)) => t,
        _ => return (vec![Event::new("tool_error", json!({"tool": step.tool, "error": format!("unknown tool '{}'", step.tool)}))], false, false),
    };
    let (log, ok) = execute_tool_opts(st, agent, &tool, &step.args, step.thoughts.clone(),
                                      opt_str(&plan.prompt), timeout, &mut ev, use_cache);
    (ev, ok, log.strikes >= FAILURE_THRESHOLD)
}


/// Shared verify logic (CLI + MCP): executes the *patched* code explicitly,
/// refuses when the tool moved on since proposal, auto-reverts on failure.
pub fn verify_patch_core(st: &Store, patch_id: i64, args_override: Option<Value>,
                         timeout: u64, fuzz: usize) -> Result<Out> {
    let p = st.get_patch(patch_id)?.with_context(|| format!("patch {patch_id} not found"))?;
    if p.status != "PENDING" { bail!("patch {patch_id} is already {} (only PENDING can verify)", p.status); }
    let tool = st.get_tool(p.tool_id)?.with_context(|| "tool deleted")?;
    let agent = st.get_agent(tool.agent_id)?.with_context(|| "agent deleted")?;
    if tool.version != p.version_before + 1 {
        bail!("tool '{}' has changed since patch #{} was proposed (v{} -> v{}); re-propose instead of verifying",
              tool.name, p.id, p.version_before + 1, tool.version);
    }
    let trigger_log = match p.trigger_log_id.and_then(|id| st.get_log(id).ok().flatten()) {
        Some(l) => Some(l),
        None => {
            let fp = if p.trigger_fp.is_empty() {
                healer::fingerprint(&p.tool_name, &p.error_trigger, &p.old_code)
            } else { p.trigger_fp.clone() };
            let by_fp = if fp.is_empty() { None } else { st.log_for_fingerprint(tool.id, &fp)? };
            by_fp.or_else(|| st.last_failed_log_for_tool(tool.id).ok().flatten())
        }
    };
    let (vargs, tprompt) = match args_override {
        Some(a) => (a, trigger_log.as_ref().and_then(|l| l.prompt.clone())),
        None => match &trigger_log {
            Some(l) => (l.input.clone(), l.prompt.clone()),
            None => (json!({}), None),
        },
    };
    let trigger_log_id = trigger_log.as_ref().map(|l| l.id);
    let mut exec_tool = tool.clone();
    exec_tool.code = p.new_code.clone();
    exec_tool.version = p.version_before + 1;
    exec_tool.code_hash = sha256_hex(&p.new_code);
    let mut ev = vec![];
    let (log, success) = execute_tool_opts(st, &agent, &exec_tool, &vargs, None, tprompt, timeout, &mut ev, false);
    let revert_if_current = |st: &Store| {
        if st.get_tool(tool.id).ok().flatten().map(|t| t.code == p.new_code).unwrap_or(false) {
            let _ = st.set_tool_code(tool.id, &p.old_code, false);
        }
    };
    if success {
        if fuzz > 0 {
            let cases = generate_fuzz_cases(&tool.name, &exec_tool.code, tool.runtime, fuzz);
            let old_r = run_cases(tool.runtime, &tool.name, &p.old_code, &cases, timeout);
            let new_r = run_cases(tool.runtime, &tool.name, &exec_tool.code, &cases, timeout);
            let regressions: Vec<Value> = old_r.iter().zip(new_r.iter())
                .filter(|(o, nw)| o.ok && !nw.ok)
                .map(|(o, nw)| json!({"args": o.args, "new_error": nw.detail})).collect();
            if !regressions.is_empty() {
                revert_if_current(st);
                st.set_patch_status(p.id, "REJECTED", Some(log.id))?;
                return Ok(Out(json!({"patch_id": p.id, "status": "REJECTED", "retry_log_id": log.id,
                    "trigger_log_id": trigger_log_id, "reason": "fuzz regressions",
                    "fuzz_regressions": regressions, "log": log}),
                    format!("patch #{} REJECTED by fuzz gate ({} regressions) — reverted", p.id, regressions.len()), exit::DOMAIN_FAIL));
            }
        }
        st.set_patch_status(p.id, "VERIFIED", Some(log.id))?;
        Ok(ok(json!({"patch_id": p.id, "status": "VERIFIED", "retry_log_id": log.id,
                     "trigger_log_id": trigger_log_id, "log": log, "fuzz_cases": fuzz}),
              format!("patch #{} VERIFIED", p.id)))
    } else {
        revert_if_current(st);
        st.set_patch_status(p.id, "REJECTED", Some(log.id))?;
        Ok(Out(json!({"patch_id": p.id, "status": "REJECTED", "retry_log_id": log.id,
                      "trigger_log_id": trigger_log_id, "reverted_to_version": p.version_before, "log": log}),
               format!("patch #{} REJECTED — tool reverted to v{}", p.id, p.version_before), exit::DOMAIN_FAIL))
    }
}

fn heal_cmd(st: &Store, c: &HealCmd) -> Result<Out> {
    match c {
        HealCmd::Analyze { log, traceback_file, code_file } => {
            let (tb, code, tool_name) = match log {
                Some(id) => {
                    let l = st.get_log(*id)?.with_context(|| format!("log {id} not found"))?;
                    (l.error.clone().unwrap_or_default(), l.code_snapshot.clone(), Some(l.tool_name.clone()))
                }
                None => {
                    let tb = match traceback_file { Some(f) => std::fs::read_to_string(f)?, None => bail!("provide --log or --traceback-file") };
                    let code = match code_file { Some(f) => std::fs::read_to_string(f)?, None => String::new() };
                    (tb, code, None)
                }
            };
            let analysis = healer::analyze_error(&tb, &code);
            let fname = analysis.function_name.clone().or(tool_name);
            let failing = fname.as_deref().and_then(|f| healer::extract_failing_function(&code, f));
            Ok(ok(json!({"analysis": analysis, "failing_function": failing}),
                  format!("error {} on line {:?}", analysis.error_type, analysis.line_number)))
        }
        HealCmd::Prompt { log } => {
            let l = st.get_log(*log)?.with_context(|| format!("log {log} not found"))?;
            if l.status != "FAILED" { bail!("log {log} is not FAILED (status={})", l.status); }
            let tool = l.tool_id.and_then(|id| st.get_tool(id).ok().flatten())
                .with_context(|| "log has no resolvable tool (tool deleted?)")?;
            let code = if l.code_snapshot.is_empty() { tool.code.clone() } else { l.code_snapshot.clone() };
            let analysis = healer::analyze_error(l.error.as_deref().unwrap_or(""), &code);
            let rag = st.search_memory(l.error.as_deref().unwrap_or(""), 3).unwrap_or_default();
            let rag_ctx = healer::build_rag_context(&rag);
            let (system, user) = healer::build_healer_prompt(&tool.name, tool.runtime, &analysis, &code,
                l.thoughts.as_deref().unwrap_or("(no thoughts captured)"), &rag_ctx);
            Ok(ok(json!({"system_prompt": system, "user_prompt": user,
                         "error_analysis": analysis, "tool": tool.name, "tool_id": tool.id,
                         "log_id": l.id, "memory_hits": rag.len()}),
                  format!("healer prompt for '{}' (log #{})", tool.name, l.id)))
        }
        HealCmd::Propose { log, tool, agent, patch_file, apply, whole, trust_shell } => {
            let raw = read_maybe_stdin(patch_file)?;
            // Resolve tool + triggering error.
            let (tool_rec, trigger_err, log_id) = if let Some(id) = log {
                let l = st.get_log(*id)?.with_context(|| format!("log {id} not found"))?;
                let t = l.tool_id.and_then(|tid| st.get_tool(tid).ok().flatten())
                    .with_context(|| "log has no resolvable tool")?;
                (t, l.error.clone().unwrap_or_default(), Some(*id))
            } else {
                let who = tool.as_ref().with_context(|| "provide --log or --tool")?;
                (tool_or_err(st, agent.as_deref(), who)?, String::new(), None)
            };
            let tool_name = tool_rec.name.clone();
            let (parsed, fmt) = healer::parse_patched_code(&raw, &tool_name);
            if parsed.is_empty() {
                return Ok(Out(json!({"error": "no code found in patch input (prose-only response rejected)", "checks": []}),
                              "patch rejected: no code found".to_string(), exit::VALIDATION_FAIL));
            }
            // Surgical splice whenever the patch defines the target function
            // (extracted + re-indented into the current file); else whole-file.
            let (new_code, mode) = if tool_rec.runtime == Runtime::Python && !whole {
                match healer::replace_function_in_code(&tool_rec.code, &tool_name, &parsed) {
                    Some(spliced) => (spliced, "surgical"),
                    None => (parsed.clone(), "whole-file"),
                }
            } else { (parsed.clone(), "whole-file") };
            let (checks, _params) = healer::validate_patch_with_source(&new_code, &parsed, tool_rec.runtime, &tool_name, Some(&tool_rec.code));
            let diff = healer::unified_diff(&tool_rec.code, &new_code);
            let (add, del) = healer::diff_stats(&tool_rec.code, &new_code);
            let passed = healer::all_passed(&checks);
            let mut payload = json!({"validated": passed, "mode": mode, "format": fmt,
                "checks": checks, "diff": diff, "diff_stats": {"added": add, "removed": del},
                "tool": tool_name, "tool_id": tool_rec.id});
            if !passed {
                return Ok(Out(payload, "patch REJECTED by validation gates".to_string(), exit::VALIDATION_FAIL));
            }
            if *apply && tool_rec.runtime == Runtime::Shell && !*trust_shell {
                if let Some(arr) = payload.get_mut("checks").and_then(|c| c.as_array_mut()) {
                    arr.push(json!({"check": "shell trust gate", "passed": false,
                        "error": "applying a shell patch requires --trust-shell on the CLI (never via MCP)"}));
                }
                payload["validated"] = json!(false);
                return Ok(Out(payload, "shell patch NOT applied: pass --trust-shell to accept sh -c code".to_string(), exit::VALIDATION_FAIL));
            }
            if !*apply {
                payload["applied"] = json!(false);
                return Ok(ok(payload, format!("patch valid ({mode}, +{add}/-{del}); re-run with --apply")));
            }
            let trigger = if trigger_err.is_empty() {
                st.last_failed_log_for_tool(tool_rec.id)?.and_then(|l| l.error).unwrap_or_default()
            } else { trigger_err };
            let trigger_log_id = match log_id {
                Some(id) => Some(id),
                None => {
                    if trigger.is_empty() { None } else {
                        let fp = healer::fingerprint(&tool_name, &trigger, &tool_rec.code);
                        st.log_for_fingerprint(tool_rec.id, &fp)?.map(|l| l.id)
                    }
                }
            };
            let pid = apply_patch_record_full(st, &tool_rec, &new_code, &raw, &trigger, trigger_log_id)?;
            payload["applied"] = json!(true);
            payload["patch_id"] = json!(pid);
            payload["trigger_log_id"] = json!(trigger_log_id);
            Ok(ok(payload, format!("patch #{pid} applied to '{}' (PENDING verify)", tool_name)))
        }
        HealCmd::Verify { patch, args, timeout, fuzz } => {
            let arg_v = match args { Some(s) => Some(parse_args_spec(s)?), None => None };
            verify_patch_core(st, *patch, arg_v, *timeout, *fuzz)
        }
        HealCmd::Revert { patch } => {
            let p = st.get_patch(*patch)?.with_context(|| format!("patch {patch} not found"))?;
            st.set_tool_code(p.tool_id, &p.old_code, false)?;
            if p.status == "PENDING" { st.set_patch_status(p.id, "REJECTED", None)?; }
            Ok(ok(json!({"patch_id": p.id, "reverted": true}), format!("tool '{}' reverted (patch #{})", p.tool_name, p.id)))
        }
        HealCmd::Recipes => {
            let v: Vec<Value> = healer::recipe_catalog().iter()
                .map(|(n, d)| json!({"name": n, "description": d})).collect();
            Ok(ok(json!(v), format!("{} auto-fix recipe(s)", v.len())))
        }
        HealCmd::AutoFix { log, apply } => heal_auto_fix(st, *log, *apply),
        HealCmd::Shadow { patch, log, tool, agent, patch_file, timeout, limit } =>
            heal_shadow(st, *patch, *log, tool.as_deref(), agent.as_deref(), patch_file.as_deref(), *timeout, *limit),
        HealCmd::Fuzz { tool, agent, patch_file, cases, timeout } =>
            heal_fuzz(st, tool, agent.as_deref(), patch_file.as_deref(), *cases, *timeout),
        HealCmd::GitExport { patch, repo, commit } => heal_git_export(st, *patch, repo, *commit),
        HealCmd::List { tool, status, limit, offset } => {
            let list = st.list_patches(*tool, status.as_deref(), *limit, *offset)?;
            let v: Vec<Value> = list.iter().map(|p| {
                let mut m = json!(p);
                if let Some(o) = m.as_object_mut() {
                    o.insert("diff_stats".into(), { let (a, d) = healer::diff_stats(&p.old_code, &p.new_code); json!({"added": a, "removed": d}) });
                }
                Value::Object(m.as_object().unwrap().clone())
            }).collect();
            Ok(ok(json!(v), format!("{} patch(es)", list.len())))
        }
    }
}

fn log_cmd(st: &Store, c: &LogCmd) -> Result<Out> {
    match c {
        LogCmd::List { agent, status, limit, offset } => {
            let aid = match agent { Some(a) => Some(agent_or_err(st, a)?.id), None => None };
            let list = st.list_logs(aid, status.as_deref(), *limit, *offset)?;
            let v: Vec<Value> = list.iter().map(|l| json!(l)).collect();
            Ok(ok(json!(v), format!("{} log(s)", list.len())))
        }
        LogCmd::Get { id } => {
            let l = st.get_log(*id)?.with_context(|| format!("log {id} not found"))?;
            Ok(ok(json!(l), format!("log #{id} {}", l.status)))
        }
        LogCmd::Chain => {
            let (checked, broken) = st.verify_chain()?;
            let good = broken == 0;
            Ok(Out(json!({"checked": checked, "broken": broken}),
                   format!("hash chain: {checked} checked, {broken} broken"),
                   if good { exit::OK } else { exit::DOMAIN_FAIL }))
        }
        LogCmd::Prune { keep } => {
            let n = st.prune_logs(*keep)?;
            Ok(ok(json!({"deleted": n, "kept": keep}), format!("pruned {n} old log(s); NOTE hash chain restarts from here")))
        }
    }
}

fn schema(st: &Store) -> Result<Out> {
    let v = json!({
        "name": "selfheal", "version": env!("CARGO_PKG_VERSION"),
        "model": "harness-native: the host agent is the LLM; this CLI is the deterministic toolkit. No API keys.",
        "exit_codes": {"0": "success", "1": "domain failure (tool failed / patch rejected / not found handled as error)", "2": "validation failure", "3": "healing required (3 consecutive failures of the same fingerprint)", "4": "config failure (doctor)"},
        "events": ["thought","tool_call","tool_result","tool_error","healing_required","final","plan_start"],
        "healing_flow": [
            "1. run/plan executes tools in sandbox; failures logged hash-chained; 3 consecutive strikes -> healing_required (exit 3)",
            "2. selfheal heal prompt --log <id>  -> {system_prompt,user_prompt,error_analysis,memory context}",
            "3. host agent writes corrected code (fenced ```python)",
            "4. selfheal heal propose --log <id> --patch-file patch.txt [--apply]  -> validation gates + diff; --apply stores PENDING patch",
            "5. selfheal heal verify --patch <id>  -> re-executes original args; VERIFIED or REJECTED+auto-revert"],
        "validation_gates": ["syntax (ast.parse)","dangerous patterns (imports/exec/eval/open/...)","defines expected function","signature preserved (python)","size limit 64KiB"],
        "types": {
            "Agent": {"id":"int","name":"string unique","system_prompt":"string","model_override":"string informational"},
            "Tool": {"id":"int","agent_id":"int","name":"string","runtime":"python|shell|builtin","code":"string","original_code":"string","version":"int","healing_attempts":"int"},
            "ExecutionLog": {"id":"int","status":"SUCCESS|FAILED|CACHED","strikes":"int (same-fingerprint streak)","error":"string?","hash":"sha256 chained (v2 length-prefixed)","fingerprint":"string","input_hash":"string","input":"json","output":"json"},
            "Patch": {"id":"int","status":"PENDING|VERIFIED|REJECTED","old_code":"string","new_code":"string","error_trigger":"string","trigger_log_id":"int?","trigger_fp":"string"},
            "Plan": {"agent":"string","prompt":"string","steps":[{"tool":"string","args":"json","thoughts":"string?","id":"string? (DAG)","depends_on":["string"]}]}
        },
        "commands": ["doctor [--deep]","init [--seed]","agent create|list|get|update|delete [--capabilities]","tool add|list|get|import|test|delete|history","run --agent A --tool T [--args JSON|@file|-] [--thoughts] [--prompt] [--timeout] [--cache]","plan --file plan.json|- [--timeout] [--no-cache] (steps may carry id/depends_on; max 12 steps)","heal analyze|prompt|propose [--apply] [--whole] [--trust-shell]|verify [--args] [--fuzz N]|revert|list|recipes|auto-fix [--apply]|shadow|fuzz|git-export","bugs list|get <fp>","report [--agent A] [--html|--out f]","watch --agent A <dir> [--recursive] [--interval-ms N] [--once]","board post|list","handoff add|list|claim [--kind K]|done","workspace show|init <dir>","log list|get|chain|prune","memory <query> [--limit]","stats","schema","export|import","mcp [--http --port N --token T|--token-file F] [--allow-origin O] (loopback; SELFHEAL_MCP_TOKEN)","harness list|detect|install|uninstall|doctor|catalog|matrix","setup [--global] [--dry-run]","hook <harness>","completions <bash|zsh|fish|powershell>"],
        "features": ["failure fingerprinting+dedup (strikes per bug)","auto-fix recipe library (5 deterministic recipes)","healing analytics report json/html","DAG parallel plans + persistent call cache","shadow A/B verify over recorded inputs","signature-derived fuzz cases + verify fuzz gate","git-native patch export (branch/diff/PR)","watch mode live reimport","project workspaces + multi-agent handoff queue"],
        "mcp_tools": crate::mcp::tool_names(),
        "stats": st.stats()?,
    });
    Ok(ok(v, "schema emitted"))
}

fn export_ws(st: &Store, out: Option<&Path>) -> Result<Out> {
    let mut agents = vec![];
    for a in st.list_agents()? {
        let tools: Vec<Value> = st.list_tools(a.id)?.iter().map(|t| json!({
            "name": t.name, "description": t.description, "runtime": t.runtime.as_str(),
            "code": t.code, "original_code": t.original_code, "is_active": t.is_active,
            "version": t.version, "healing_attempts": t.healing_attempts})).collect();
        agents.push(json!({"name": a.name, "system_prompt": a.system_prompt,
                          "model_override": a.model_override, "tools": tools}));
    }
    let doc = json!({"format": "selfheal-export/1", "exported_at": now_iso(), "agents": agents,
                     "stats": st.stats()?});
    let text = serde_json::to_string_pretty(&doc)?;
    match out {
        Some(p) => {
            if p.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                bail!("refusing to write export through symlink {}", p.display());
            }
            std::fs::write(p, &text)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
            }
            Ok(ok(json!({"written": p.display().to_string()}), format!("exported to {}", p.display())))
        }
        None => { println!("{text}"); Ok(ok(json!({"agents": agents.len()}), "exported to stdout")) }
    }
}

fn import_ws(st: &Store, file: &Path) -> Result<Out> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let doc: Value = serde_json::from_str(&text).context("invalid export JSON")?;
    let mut created_agents = 0; let mut created_tools = 0; let mut updated_tools = 0;
    let mut skipped: Vec<Value> = vec![];
    for a in doc.get("agents").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name.is_empty() { continue; }
        let agent = match st.get_agent_by_name(name)? {
            Some(existing) => existing,
            None => { created_agents += 1; st.create_agent(name,
                a.get("system_prompt").and_then(|v| v.as_str()).unwrap_or(""),
                a.get("model_override").and_then(|v| v.as_str()).unwrap_or(""))? }
        };
        for t in a.get("tools").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
            let tname = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let code = t.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let desc = t.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let rt = Runtime::parse(t.get("runtime").and_then(|v| v.as_str()).unwrap_or("python")).unwrap_or(Runtime::Python);
            // Same gates as interactive creation: imported code is agent-supplied input.
            let valid = healer::valid_tool_name(tname) && code.len() <= sandbox::MAX_CODE_BYTES && match rt {
                Runtime::Python => healer::function_range(code, tname).is_some()
                    && healer::all_passed(&healer::validate_patch(code, rt, tname, None).0),
                _ => !code.trim().is_empty(),
            };
            if !valid {
                skipped.push(json!({"name": tname, "reason": "validation failed (name/size/def/dangerous-pattern)"}));
                continue;
            }
            match st.get_tool_by_name(agent.id, tname)? {
                Some(existing) => {
                    if existing.code != code { st.set_tool_code(existing.id, code, false)?; updated_tools += 1; }
                }
                None => { st.create_tool(agent.id, tname, desc, rt, code)?; created_tools += 1; }
            }
        }
    }
    Ok(ok(json!({"created_agents": created_agents, "created_tools": created_tools,
                 "updated_tools": updated_tools, "skipped": skipped}),
          format!("imported: +{created_agents} agents, +{created_tools} tools, ~{updated_tools} updated, {} skipped", skipped.len())))
}

fn completions(shell: &str) -> Result<Out> {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let mut buf = vec![];
    match shell.to_ascii_lowercase().as_str() {
        "bash" => clap_complete::generate(clap_complete::shells::Bash, &mut cmd, "selfheal", &mut buf),
        "zsh" => clap_complete::generate(clap_complete::shells::Zsh, &mut cmd, "selfheal", &mut buf),
        "fish" => clap_complete::generate(clap_complete::shells::Fish, &mut cmd, "selfheal", &mut buf),
        "powershell" => clap_complete::generate(clap_complete::shells::PowerShell, &mut cmd, "selfheal", &mut buf),
        other => bail!("unknown shell '{other}' (bash|zsh|fish|powershell)"),
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    print!("{text}");
    Ok(ok(json!({"shell": shell, "bytes": text.len()}), format!("completions for {shell}")))
}

// silence unused-import warnings for helpers used across modules
#[allow(dead_code)]
fn _unused(_h: String) -> String { sha256_hex(&_h) }

// ── shared patch helpers ──────────────────────────────────────────────

pub fn apply_patch_record_full(st: &Store, tool: &Tool, new_code: &str, raw: &str, trigger: &str,
                               trigger_log_id: Option<i64>) -> Result<i64> {
    let trigger_fp = if trigger.is_empty() { String::new() }
        else { healer::fingerprint(&tool.name, trigger, &tool.code) };
    let patch = Patch { id: 0, tool_id: tool.id, tool_name: tool.name.clone(),
        version_before: tool.version, old_code: tool.code.clone(), new_code: new_code.to_string(),
        healer_response: raw.to_string(), error_trigger: trigger.to_string(),
        status: "PENDING".into(), retry_log_id: None, created_at: now_iso(), verified_at: String::new(),
        trigger_log_id, trigger_fp };
    let pid = st.create_patch(&patch)?;
    st.set_tool_code(tool.id, new_code, true)?;
    Ok(pid)
}

/// Parse a healer response and splice it into the tool (mirrors propose).
fn resolve_new_code(tool: &Tool, raw: &str) -> Result<Option<(String, String)>> {
    let (parsed, _fmt) = healer::parse_patched_code(raw, &tool.name);
    if parsed.is_empty() { return Ok(None); }
    if tool.runtime == Runtime::Python {
        if let Some(spliced) = healer::replace_function_in_code(&tool.code, &tool.name, &parsed) {
            return Ok(Some((spliced, "surgical".into())));
        }
    }
    Ok(Some((parsed, "whole-file".into())))
}

// ── bugs (fingerprint groups) ─────────────────────────────────────────

fn bugs_cmd(st: &Store, c: &BugsCmd) -> Result<Out> {
    let verified_fps = st.verified_trigger_fps();
    match c {
        BugsCmd::List { agent, limit } => {
            let aid = match agent { Some(a) => Some(agent_or_err(st, a)?.id), None => None };
            let mut bugs = st.bugs_aggregate(aid)?;
            for b in &mut bugs {
                let fp = b.get("fingerprint").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let analysis = healer::analyze_error(b.get("example_error").and_then(|v| v.as_str()).unwrap_or(""), "");
                if let Some(m) = b.as_object_mut() {
                    m.insert("error_type".into(), json!(analysis.error_type));
                    m.insert("resolved".into(), json!(verified_fps.contains(&fp)));
                }
            }
            let lim = (*limit).clamp(1, 1000) as usize;
            bugs.truncate(lim);
            Ok(ok(json!({"bugs": bugs}), format!("{} bug fingerprint(s)", bugs.len())))
        }
        BugsCmd::Get { fingerprint } => {
            let matched = st.bugs_by_prefix(fingerprint)?;
            let v: Vec<Value> = matched.iter().map(|l| json!(l)).collect();
            Ok(ok(json!({"fingerprint": fingerprint, "logs": v}),
                  format!("{} log(s) for fingerprint", v.len())))
        }
    }
}

/// MCP bug list (aggregate query, verified-resolution annotated).
pub fn bugs_list(st: &Store, agent_id: Option<i64>) -> Result<Vec<Value>> {
    let verified_fps = st.verified_trigger_fps();
    let mut bugs = st.bugs_aggregate(agent_id)?;
    for b in &mut bugs {
        let fp = b.get("fingerprint").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if let Some(m) = b.as_object_mut() {
            m.insert("resolved".into(), json!(verified_fps.contains(&fp)));
        }
    }
    Ok(bugs)
}

// ── analytics report ──────────────────────────────────────────────────

fn parse_epoch(s: &str) -> Option<i64> {
    // ISO8601 Z -> epoch seconds (days-from-civil inverse of store::now_iso).
    let b = s.as_bytes();
    if b.len() < 19 { return None; }
    let num = |a: usize, b2: usize| s.get(a..b2)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec)
}

pub fn build_report(st: &Store, agent_filter: Option<i64>) -> Result<Value> {
    let mut tools = st.tool_aggregates(agent_filter)?;
    let counts = st.patch_counts_by_tool()?;
    for e in &mut tools {
        let runs = e["runs"].as_i64().unwrap_or(0);
        let failures = e["failures"].as_i64().unwrap_or(0);
        e["failure_rate"] = json!(if runs > 0 { failures as f64 / runs as f64 } else { 0.0 });
        e["avg_duration_ms"] = json!(if runs > 0 { e["duration_ms_total"].as_f64().unwrap_or(0.0) / runs as f64 } else { 0.0 });
        let (v, r, p) = counts.get(&e["tool_id"].as_i64().unwrap_or(0)).cloned().unwrap_or((0, 0, 0));
        e["patches_verified"] = json!(v); e["patches_rejected"] = json!(r); e["patches_pending"] = json!(p);
        e["verify_rate"] = if v + r > 0 { json!(v as f64 / (v + r) as f64) } else { Value::Null };
    }
    let first_failure = st.first_failure_by_fp()?;
    let patches = st.list_patches(None, None, 1000, 0).unwrap_or_default();
    let mut heal_secs: Vec<f64> = vec![];
    for p in patches.iter().filter(|x| x.status == "VERIFIED") {
        if let Some((first_created, _)) = first_failure.get(&p.trigger_fp) {
            let end_at = if p.verified_at.is_empty() { &p.created_at } else { &p.verified_at };
            if let (Some(a), Some(b)) = (parse_epoch(first_created), parse_epoch(end_at)) {
                if b >= a { heal_secs.push((b - a) as f64); }
            }
        }
    }
    let verified = patches.iter().filter(|x| x.status == "VERIFIED").count();
    let rejected = patches.iter().filter(|x| x.status == "REJECTED").count();
    let pending = patches.iter().filter(|x| x.status == "PENDING").count();
    let verified_fps = st.verified_trigger_fps();
    let open_bugs = first_failure.keys().filter(|fp| !verified_fps.contains(*fp)).count();
    Ok(json!({
        "generated_at": now_iso(), "stats": st.stats()?, "cache": st.cache_stats(),
        "tools": tools,
        "healing": {"verified": verified, "rejected": rejected, "pending": pending,
                    "verify_rate": if verified + rejected > 0 { verified as f64 / (verified + rejected) as f64 } else { 0.0 },
                    "mean_seconds_to_heal": if heal_secs.is_empty() { Value::Null } else { json!(heal_secs.iter().sum::<f64>() / heal_secs.len() as f64) },
                    "healed_bugs": heal_secs.len()},
        "open_bugs": open_bugs,
    }))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn report_html(rep: &Value) -> String {
    let mut rows = String::new();
    if let Some(tools) = rep.get("tools").and_then(|v| v.as_array()) {
        for t in tools {
            let g = |k: &str| t.get(k).map(|v| v.to_string()).unwrap_or_default();
            rows.push_str(&format!("<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                html_escape(t.get("tool").and_then(|v| v.as_str()).unwrap_or("")),
                g("runs"), g("failure_rate"), g("fingerprints"), g("flaky_inputs"),
                g("patches_verified"), g("patches_rejected")));
        }
    }
    format!(r#"<!doctype html><meta charset="utf-8"><title>selfheal report</title>
<style>body{{font-family:system-ui,sans-serif;margin:2rem;background:#0b0e14;color:#d6deeb}}table{{border-collapse:collapse}}td,th{{border:1px solid #263048;padding:.4rem .8rem}}th{{background:#16202f}}code{{color:#7fdbca}}</style>
<h1>selfheal healing report</h1><p>Generated <code>{}</code></p><pre>{}</pre>
<table><tr><th>tool</th><th>runs</th><th>failure_rate</th><th>bugs</th><th>flaky inputs</th><th>verified</th><th>rejected</th></tr>
{}</table>"#,
        html_escape(rep.get("generated_at").and_then(|v| v.as_str()).unwrap_or("")),
        html_escape(&serde_json::to_string_pretty(&rep.get("healing").cloned().unwrap_or(Value::Null)).unwrap_or_default()),
        rows)
}

fn report_cmd(st: &Store, agent: Option<&str>, html: bool, out: Option<&Path>) -> Result<Out> {
    let aid = match agent { Some(a) => Some(agent_or_err(st, a)?.id), None => None };
    let rep = build_report(st, aid)?;
    let to_html = html || out.map(|p| p.extension().map(|e| e == "html").unwrap_or(false)).unwrap_or(false);
    if let Some(path) = out {
        let content = if to_html { report_html(&rep) } else { serde_json::to_string_pretty(&rep)? };
        std::fs::write(path, &content).with_context(|| format!("write {}", path.display()))?;
        let mut payload = rep.clone();
        if let Some(m) = payload.as_object_mut() { m.insert("written".into(), json!(path.display().to_string())); }
        return Ok(ok(payload, format!("report written to {}", path.display())));
    }
    if to_html { print!("{}", report_html(&rep)); return Ok(ok(rep, "report (html to stdout)")); }
    Ok(ok(rep, "report"))
}

// ── handoff queue ─────────────────────────────────────────────────────

fn handoff_cmd(st: &Store, c: &HandoffCmd) -> Result<Out> {
    match c {
        HandoffCmd::Add { from, to, kind, payload, log } => {
            let payload_v = parse_args_spec(payload)?;
            let id = st.handoff_add(from, to, kind, &payload_v, *log)?;
            Ok(ok(json!({"id": id, "status": "PENDING"}), format!("handoff #{id} -> {to}")))
        }
        HandoffCmd::List { agent, status, limit } => {
            let list = st.handoff_list(agent.as_deref(), status.as_deref(), *limit)?;
            Ok(ok(json!(list), "handoff list"))
        }
        HandoffCmd::Claim { agent, kind } => {
            let item = st.handoff_claim(agent, kind.as_deref())?;
            Ok(ok(json!({"claimed": item}), "handoff claim"))
        }
        HandoffCmd::Done { id, status } => {
            if !st.handoff_set_status(*id, status)? { bail!("handoff {id} not found"); }
            Ok(ok(json!({"id": id, "status": status}), format!("handoff #{id} {status}")))
        }
    }
}

// ── workspace ─────────────────────────────────────────────────────────

fn workspace_cmd(st: &Store, cli: &Cli, c: &WorkspaceCmd) -> Result<Out> {
    match c {
        WorkspaceCmd::Show => {
            let ws = cli.workspace.clone()
                .or_else(|| std::env::var("SELFHEAL_WORKSPACE").ok().filter(|s| !s.is_empty()).map(PathBuf::from));
            Ok(ok(json!({"workspace": ws.as_ref().map(|p| p.display().to_string()),
                         "db_path": st.path.as_ref().map(|p| p.display().to_string()),
                         "stats": st.stats()?}), "workspace"))
        }
        WorkspaceCmd::Init { dir } => {
            let db = dir.join(".selfheal/selfheal.db");
            let st2 = Store::open(&db)?;
            Ok(ok(json!({"workspace": dir.display().to_string(), "db_path": db.display().to_string(),
                         "stats": st2.stats()?}), format!("workspace initialised at {}", dir.display())))
        }
    }
}

// ── auto-fix / shadow / fuzz / git-export ─────────────────────────────

pub fn heal_auto_fix(st: &Store, log_id: i64, apply: bool) -> Result<Out> {
    let l = st.get_log(log_id)?.with_context(|| format!("log {log_id} not found"))?;
    let tool = l.tool_id.and_then(|id| st.get_tool(id).ok().flatten())
        .with_context(|| "log has no resolvable tool")?;
    let snapshot = if l.code_snapshot.is_empty() { tool.code.clone() } else { l.code_snapshot.clone() };
    let analysis = healer::analyze_error(l.error.as_deref().unwrap_or(""), &snapshot);
    let hits = healer::auto_fix(&snapshot, &tool.name, &analysis);
    let mut tried: Vec<Value> = vec![];
    for hit in &hits {
        // Splice the snapshot-derived fix into the *current* tool code.
        let new_code = if snapshot == tool.code { hit.new_code.clone() } else {
            match healer::function_range(&hit.new_code, &tool.name) {
                Some((s, e)) => {
                    let fn_text = hit.new_code.lines().skip(s).take(e - s).collect::<Vec<_>>().join("\n");
                    healer::replace_function_in_code(&tool.code, &tool.name, &fn_text)
                        .unwrap_or_else(|| hit.new_code.clone())
                }
                None => hit.new_code.clone(),
            }
        };
        let (checks, _) = healer::validate_patch(&new_code, tool.runtime, &tool.name, Some(&tool.code));
        let passed = healer::all_passed(&checks);
        tried.push(json!({"recipe": hit.recipe, "explanation": hit.explanation,
                          "validated": passed, "checks": checks,
                          "diff": healer::unified_diff(&tool.code, &new_code)}));
        if passed {
            let mut payload = json!({"recipe": hit.recipe, "explanation": hit.explanation,
                "validated": true, "checks": tried.last().unwrap()["checks"],
                "diff": tried.last().unwrap()["diff"], "tried": tried});
            if apply {
                let pid = apply_patch_record_full(st, &tool, &new_code, &hit.new_code,
                                                  l.error.as_deref().unwrap_or(""), Some(log_id))?;
                payload["applied"] = json!(true); payload["patch_id"] = json!(pid);
                return Ok(ok(payload, format!("auto-fix '{}' applied as patch #{pid}", hit.recipe)));
            }
            payload["applied"] = json!(false);
            return Ok(ok(payload, format!("auto-fix '{}' validated; re-run with --apply", hit.recipe)));
        }
    }
    Ok(Out(json!({"error": "no recipe produced a valid patch", "tried": tried,
                  "recipes": healer::recipe_catalog().iter().map(|(n, d)| json!({"name": n, "description": d})).collect::<Vec<_>>()}),
           "auto-fix: no valid recipe".to_string(), exit::DOMAIN_FAIL))
}

struct CaseResult { args: Value, ok: bool, detail: Value }
fn run_cases(runtime: Runtime, name: &str, code: &str, cases: &[Value], timeout: u64) -> Vec<CaseResult> {
    if runtime == Runtime::Python {
        if let Some(batch) = sandbox::run_python_cases(name, code, cases, timeout) {
            if batch.len() == cases.len() {
                return batch.into_iter().zip(cases.iter()).map(|(o, a)| CaseResult {
                    args: a.clone(), ok: o.ok, detail: o.detail }).collect();
            }
        }
    }
    if cases.len() > 4 {
        // Bounded parallelism for shell/builtin (and batch-fallback python).
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(4).max(1);
        let chunks: Vec<&[Value]> = cases.chunks((cases.len() + workers - 1) / workers).collect();
        let mut out: Vec<CaseResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunks.iter().map(|chunk| {
                let code_s = code.to_string(); let name_s = name.to_string();
                scope.spawn(move || chunk.iter().map(|a| {
                    let o = sandbox::run_tool(runtime, &name_s, &code_s, a, timeout);
                    CaseResult { args: a.clone(), ok: o.ok,
                                 detail: if o.ok { o.output } else { json!(o.error) } }
                }).collect::<Vec<_>>())
            }).collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        out.sort_by_key(|c| cases.iter().position(|x| x == &c.args).unwrap_or(usize::MAX));
        return out;
    }
    cases.iter().map(|a| {
        let o = sandbox::run_tool(runtime, name, code, a, timeout);
        CaseResult { args: a.clone(), ok: o.ok, detail: if o.ok { o.output } else { json!(o.error) } }
    }).collect()
}

fn generate_fuzz_cases(tool_name: &str, code: &str, runtime: Runtime, n: usize) -> Vec<Value> {
    let params = if runtime == Runtime::Python { healer::naive_params(code, tool_name) } else { vec![] };
    if params.is_empty() { return vec![json!({}), json!({"text": "hello"}), json!({"a": 1, "b": 2})]; }
    let pool = |ann: Option<&str>, _name: &str| -> Vec<Value> {
        match ann.map(|a| a.trim()) {
            Some(a) if a.starts_with("int") => vec![json!(0), json!(1), json!(-1), json!(42), json!(1000000)],
            Some(a) if a.starts_with("float") => vec![json!(0.0), json!(-1.5), json!(3.14), json!(1e9)],
            Some(a) if a.starts_with("bool") => vec![json!(true), json!(false)],
            Some(a) if a.starts_with("list") => vec![json!([]), json!([1, 2]), json!(["a"])],
            Some(a) if a.starts_with("dict") => vec![json!({}), json!({"k": 1})],
            _ => vec![json!(""), json!("a"), json!("hello world"), json!("x".repeat(100)), json!("héllo")],
        }
    };
    let pools: Vec<Vec<Value>> = params.iter().map(|p| pool(p.annotation.as_deref(), &p.name)).collect();
    let mut cases: Vec<Value> = vec![];
    let base: Vec<Value> = pools.iter().map(|p| p[0].clone()).collect();
    let mk = |vals: &[Value]| -> Value {
        json!(params.iter().zip(vals.iter()).map(|(p, v)| (p.name.clone(), v.clone())).collect::<serde_json::Map<_, _>>())
    };
    cases.push(mk(&base));
    // One-param-at-a-time variations.
    for (pi, pool) in pools.iter().enumerate() {
        for v in pool.iter().skip(1) {
            let mut vals = base.clone(); vals[pi] = v.clone();
            cases.push(mk(&vals));
            if cases.len() >= n { return cases; }
        }
    }
    // Deterministic pseudo-random combos (LCG seeded by code hash).
    let mut state = sha256_hex(code).bytes().take(8).fold(0u64, |a, b| (a << 8) | b as u64) | 1;
    let mut next = move || { state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (state >> 33) as usize };
    while cases.len() < n {
        let vals: Vec<Value> = pools.iter().map(|p| p[next() % p.len()].clone()).collect();
        cases.push(mk(&vals));
    }
    cases
}

fn shadow_compare(st: &Store, tool: &Tool, old_code: &str, new_code: &str, timeout: u64, limit: i64) -> Result<Value> {
    let inputs = st.distinct_inputs_for_tool(tool.id, limit)?;
    let old_r = run_cases(tool.runtime, &tool.name, old_code, &inputs, timeout);
    let new_r = run_cases(tool.runtime, &tool.name, new_code, &inputs, timeout);
    let (mut agree, mut regressions, mut improvements, mut changed) = (0, vec![], vec![], vec![]);
    for (o, nw) in old_r.iter().zip(new_r.iter()) {
        match (o.ok, nw.ok) {
            (true, true) => if o.detail == nw.detail { agree += 1; } else { changed.push(json!({"args": o.args, "old": o.detail, "new": nw.detail})); },
            (true, false) => regressions.push(json!({"args": o.args, "new_error": nw.detail})),
            (false, true) => improvements.push(json!({"args": o.args, "new": nw.detail})),
            (false, false) => agree += 1,
        }
    }
    let changed_cases: Vec<Value> = changed.iter().take(10).cloned().collect();
    Ok(json!({"total": inputs.len(), "agree": agree, "changed": changed.len(),
              "regressions": regressions, "improvements": improvements,
              "changed_cases": changed_cases}))
}

fn heal_shadow(st: &Store, patch: Option<i64>, log: Option<i64>, tool_s: Option<&str>,
               agent: Option<&str>, patch_file: Option<&str>, timeout: u64, limit: i64) -> Result<Out> {
    let (tool, old_code, new_code) = if let Some(pid) = patch {
        let p = st.get_patch(pid)?.with_context(|| format!("patch {pid} not found"))?;
        let t = st.get_tool(p.tool_id)?.with_context(|| "tool deleted")?;
        (t, p.old_code.clone(), p.new_code.clone())
    } else {
        let pf = patch_file.with_context(|| "provide --patch <id> or --patch-file with --log/--tool")?;
        let raw = read_maybe_stdin(pf)?;
        let t = if let Some(lid) = log {
            let l = st.get_log(lid)?.with_context(|| format!("log {lid} not found"))?;
            l.tool_id.and_then(|id| st.get_tool(id).ok().flatten()).with_context(|| "log has no tool")?
        } else {
            tool_or_err(st, agent, tool_s.with_context(|| "provide --tool or --log")?)?
        };
        let resolved = resolve_new_code(&t, &raw)?.with_context(|| "no code found in patch file")?;
        (t.clone(), t.code.clone(), resolved.0)
    };
    let report = shadow_compare(st, &tool, &old_code, &new_code, timeout, limit)?;
    let regs = report["regressions"].as_array().unwrap().len();
    Ok(Out(json!({"tool": tool.name, "shadow": report}),
           format!("shadow: {} regression(s) over {} case(s)", regs, report["total"]),
           if regs > 0 { exit::DOMAIN_FAIL } else { exit::OK }))
}

fn heal_fuzz(st: &Store, tool_s: &str, agent: Option<&str>, patch_file: Option<&str>, n: usize, timeout: u64) -> Result<Out> {
    let tool = tool_or_err(st, agent, tool_s)?;
    let cases = generate_fuzz_cases(&tool.name, &tool.code, tool.runtime, n.max(1));
    let current = run_cases(tool.runtime, &tool.name, &tool.code, &cases, timeout);
    let mut payload = json!({"tool": tool.name, "cases": cases.len(),
        "current_passed": current.iter().filter(|c| c.ok).count(),
        "current_failed": current.iter().filter(|c| !c.ok).count(),
        "current_failures": current.iter().filter(|c| !c.ok).take(20)
            .map(|c| json!({"args": c.args, "error": c.detail})).collect::<Vec<_>>()});
    let mut code = exit::OK;
    if let Some(pf) = patch_file {
        let raw = read_maybe_stdin(pf)?;
        let resolved = resolve_new_code(&tool, &raw)?;
        match resolved {
            None => { payload["patch_error"] = json!("no code found in patch file"); code = exit::VALIDATION_FAIL; }
            Some((new_code, _mode)) => {
                let (parsed_src, _) = healer::parse_patched_code(&raw, &tool.name);
                let (checks, _) = healer::validate_patch_with_source(&new_code, &parsed_src, tool.runtime, &tool.name, Some(&tool.code));
                let patched = run_cases(tool.runtime, &tool.name, &new_code, &cases, timeout);
                let regressions: Vec<Value> = current.iter().zip(patched.iter())
                    .filter(|(o, nw)| o.ok && !nw.ok)
                    .map(|(o, nw)| json!({"args": o.args, "new_error": nw.detail})).collect();
                payload["patch_checks"] = json!(checks);
                payload["patched_passed"] = json!(patched.iter().filter(|c| c.ok).count());
                payload["regressions"] = json!(regressions);
                if !regressions.is_empty() { code = exit::DOMAIN_FAIL; }
            }
        }
    }
    let passed = payload["patched_passed"].as_u64().unwrap_or(payload["current_passed"].as_u64().unwrap_or(0));
    Ok(Out(payload, format!("fuzz {}: {passed} passed", n), code))
}

fn heal_git_export(st: &Store, patch_id: i64, repo: &Path, commit: bool) -> Result<Out> {
    let p = st.get_patch(patch_id)?.with_context(|| format!("patch {patch_id} not found"))?;
    let git = |args: &[&str]| -> Result<std::process::Output> {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(repo).args(args);
        for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
                  "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_NAMESPACE"] {
            cmd.env_remove(v);
        }
        cmd.output().with_context(|| "run git (is git installed?)")
    };
    let probe = git(&["rev-parse", "--is-inside-work-tree"])?;
    if !probe.status.success() { bail!("{} is not a git repository", repo.display()); }
    let safe_tool: String = p.tool_name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let branch = format!("selfheal/{}-v{}-patch{}", safe_tool, p.version_before + 1, p.id);
    let dir = repo.join(".selfheal/patches").join(format!("patch-{}", p.id));
    std::fs::create_dir_all(&dir)?;
    let diff = healer::unified_diff(&p.old_code, &p.new_code);
    let pr = format!("# selfheal patch #{} — {} (v{} → v{})\n\nStatus: **{}**\n\n## Trigger\n```\n{}\n```\n\n## Diff\n```diff\n{}\n```\n\nGenerated by selfheal from patch #{}. Verify before merging: `selfheal heal verify --patch {}`.\n",
        p.id, p.tool_name, p.version_before, p.version_before + 1, p.status,
        p.error_trigger.chars().take(2000).collect::<String>(), diff, p.id, p.id);
    let ext = match st.get_tool(p.tool_id).ok().flatten().map(|x| x.runtime) {
        Some(Runtime::Shell) => "sh",
        Some(Runtime::Builtin) => "txt",
        _ => "py",
    };
    let new_file = format!("{safe_tool}.{ext}");
    let orig_file = format!("{safe_tool}.orig.{ext}");
    let dir_canon = dir.canonicalize()?;
    for (name, content) in [(&new_file, &p.new_code), (&orig_file, &p.old_code),
                            (&"patch.diff".to_string(), &diff), (&"PR.md".to_string(), &pr)] {
        let target = dir.join(name);
        let parent_canon = target.parent().with_context(|| "bad export path")?.canonicalize()?;
        if parent_canon != dir_canon {
            bail!("refusing git-export write outside {}", dir.display());
        }
        std::fs::write(&target, content)?;
    }
    // Branch (create or reuse), stage artifacts, optional commit. Fail closed:
    // never stage/commit onto whatever branch happens to be active.
    let created = git(&["checkout", "-b", &branch])?;
    if !created.status.success() {
        let reuse = git(&["checkout", &branch])?;
        if !reuse.status.success() {
            bail!("git checkout failed for branch {branch}: {}", String::from_utf8_lossy(&reuse.stderr).trim());
        }
    }
    git(&["add", "--", &format!(".selfheal/patches/patch-{}", p.id)])?;
    let mut commit_hash = Value::Null;
    if commit {
        let msg = format!("selfheal: patch #{} for {} (v{}->v{})\n\nTrigger: {}\nStatus at export: {}",
            p.id, p.tool_name, p.version_before, p.version_before + 1,
            p.error_trigger.chars().take(300).collect::<String>(), p.status);
        let patch_dir_arg = format!(".selfheal/patches/patch-{}", p.id);
        let c = git(&["commit", "-m", &msg, "--", &patch_dir_arg])?;
        if c.status.success() {
            let h = git(&["rev-parse", "HEAD"])?;
            commit_hash = json!(String::from_utf8_lossy(&h.stdout).trim());
        } else {
            bail!("git commit failed: {}", String::from_utf8_lossy(&c.stderr));
        }
    }
    Ok(ok(json!({"patch_id": p.id, "branch": branch, "commit": commit_hash,
                 "files": [format!(".selfheal/patches/patch-{}/{new_file}", p.id),
                           format!(".selfheal/patches/patch-{}/patch.diff", p.id),
                           format!(".selfheal/patches/patch-{}/PR.md", p.id)],
                 "pr_markdown": pr, "diff": diff}),
          format!("git export: branch {branch}{}", if commit { " committed" } else { " (staged; pass --commit to commit)" })))
}

// ── watch mode ────────────────────────────────────────────────────────

fn watch_import_file(st: &Store, agent_id: i64, path: &Path) -> (Vec<String>, Vec<String>, Vec<String>, bool) {
    // Returns (created, updated, tool_names_present, ok). ok=false (unreadable
    // or oversized) means "do not record the hash" — the file is retried next pass.
    let mut created = vec![]; let mut updated = vec![]; let mut names: Vec<String> = vec![];
    let Ok(src) = std::fs::read_to_string(path) else { return (created, updated, names, false) };
    if src.len() > sandbox::MAX_CODE_BYTES { return (created, updated, names, false); }
    let is_sh = path.extension().map(|x| x == "sh").unwrap_or(false);
    if is_sh {
        names.push(path.file_stem().unwrap().to_string_lossy().into_owned());
    } else {
        for line in src.lines() {
            if line.starts_with(' ') || line.starts_with('\t') { continue; }
            let Some(rest) = line.trim_start().strip_prefix("def ") else { continue };
            let Some(name) = rest.split('(').next() else { continue };
            let name = name.trim();
            if !name.is_empty() { names.push(name.to_string()); }
        }
        // Validate python files before registering anything from them.
        for name in &names {
            let (checks, _) = healer::validate_patch(&src, Runtime::Python, name, None);
            if !healer::all_passed(&checks) { return (created, updated, names, false); }
        }
    }
    for name in &names {
        let rt = if is_sh { Runtime::Shell } else { Runtime::Python };
        match st.get_tool_by_name(agent_id, name) {
            Ok(Some(existing)) => {
                if existing.code != src { let _ = st.set_tool_code(existing.id, &src, false); updated.push(name.clone()); }
            }
            Ok(None) => {
                if st.create_tool(agent_id, name, &format!("watched: {}", path.display()), rt, &src).is_ok() {
                    created.push(name.clone());
                }
            }
            Err(_) => {}
        }
    }
    (created, updated, names, true)
}

fn watch_cmd(st: &Store, agent_s: &str, dir: &Path, recursive: bool, interval_ms: u64, once: bool) -> Result<Out> {
    let agent = agent_or_err(st, agent_s)?;
    use std::collections::{HashMap, HashSet};
    let mut known: HashMap<PathBuf, String> = HashMap::new();
    let mut file_tools: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let mut all_created: Vec<String> = vec![];
    let mut all_updated: Vec<String> = vec![];
    let mut scanned: usize;
    loop {
        // current hashes
        let mut files = vec![];
        let _ = import_walk(dir, recursive, &mut files);
        files.sort();
        scanned = files.len();
        let mut current: HashMap<PathBuf, String> = HashMap::new();
        for f in &files {
            if let Ok(b) = std::fs::read(f) { current.insert(f.clone(), sha256_hex(&String::from_utf8_lossy(&b))); }
        }
        // changed / new (hash recorded only after successful import)
        for (f, h) in &current {
            if known.get(f) == Some(h) { continue; }
            let (c, u, names, ok) = watch_import_file(st, agent.id, f);
            if !ok { continue; }
            known.insert(f.clone(), h.clone());
            let prev = file_tools.insert(f.clone(), names.clone()).unwrap_or_default();
            for old in &prev {
                if !names.contains(old) {
                    if let Ok(Some(t)) = st.get_tool_by_name(agent.id, old) { let _ = st.set_tool_active(t.id, false); }
                    if !once { println!("{}", json!({"type": "watch_tool_deactivated", "tool": old, "reason": "definition removed", "file": f.display().to_string()}).to_string()); }
                }
            }
            if !once {
                for name in &c { println!("{}", json!({"type": "watch_tool_created", "tool": name, "file": f.display().to_string()}).to_string()); }
                for name in &u { println!("{}", json!({"type": "watch_tool_updated", "tool": name, "file": f.display().to_string()}).to_string()); }
            }
            all_created.extend(c); all_updated.extend(u);
        }
        // deleted files: deactivate their tools, evict tracking
        let vanished: Vec<PathBuf> = file_tools.keys().filter(|f| !current.contains_key(*f)).cloned().collect();
        for f in vanished {
            known.remove(&f);
            if let Some(names) = file_tools.remove(&f) {
                for name in names {
                    if let Ok(Some(t)) = st.get_tool_by_name(agent.id, &name) { let _ = st.set_tool_active(t.id, false); }
                    if !once { println!("{}", json!({"type": "watch_tool_deactivated", "tool": name, "file": f.display().to_string()}).to_string()); }
                }
            }
        }
        if once {
            return Ok(ok(json!({"scanned": scanned, "created": all_created, "updated": all_updated}),
                         format!("watch once: {} created, {} updated", all_created.len(), all_updated.len())));
        }
        std::thread::sleep(std::time::Duration::from_millis(interval_ms.max(50)));
        let _ = HashSet::<String>::new();
    }
}

fn board_cmd(st: &Store, c: &BoardCmd) -> Result<Out> {
    match c {
        BoardCmd::Post { author, topic, body, log } => {
            let id = st.board_post(author, topic, body, *log)?;
            Ok(ok(json!({"id": id}), format!("board post #{id} on '{topic}'")))
        }
        BoardCmd::List { topic, limit } => {
            let posts = st.board_list(topic.as_deref(), *limit)?;
            Ok(ok(json!(posts), "board list"))
        }
    }
}

// ── harness install / setup / hooks (restored) ────────────────────────

fn harness_db_env(cli: &Cli) -> Option<String> {
    if cli.db.is_some() || cli.workspace.is_some() || std::env::var("SELFHEAL_DB").is_ok() {
        Some(crate::store::resolve_db_path(cli.db.as_deref(), cli.workspace.as_deref()).display().to_string())
    } else { None }
}

fn harness_cmd(st: &Store, cli: &Cli, c: &HarnessCmd) -> Result<Out> {
    let project = std::env::current_dir()?;
    let _ = st;
    match c {
        HarnessCmd::List => {
            let reg = crate::harness::registry()?;
            let v: Vec<Value> = reg.iter().map(|h| json!({"id": h.id, "name": h.name, "category": h.cat,
                "tier": h.tier, "skills": !h.skills.is_empty(), "mcp": h.mcp.is_some(),
                "rules": h.rules, "notes": h.notes})).collect();
            Ok(ok(json!({"count": v.len(), "harnesses": v}), format!("{} harnesses", v.len())))
        }
        HarnessCmd::Detect => {
            let d = crate::harness::detect(&project);
            let found: Vec<_> = d.iter().filter(|x| x.detected).collect();
            Ok(ok(json!({"detected": found, "all": d}),
                  format!("{} harness(es) detected", found.len())))
        }
        HarnessCmd::Install { harness, global, dry_run } => {
            let opts = crate::harness::InstallOpts { project: &project,
                db_path: harness_db_env(cli), global: *global, dry_run: *dry_run };
            let targets: Vec<crate::harness::Harness> = match harness.as_deref() {
                None | Some("all") => crate::harness::registry()?,
                Some(id) => vec![crate::harness::by_id(id)?],
            };
            let mut reports = vec![];
            for h in &targets { reports.push(crate::harness::install_one(h, &opts)?); }
            let changed = reports.iter().flat_map(|r| r["actions"].as_array().cloned().unwrap_or_default())
                .filter(|a| a.get("changed").and_then(|v| v.as_bool()).unwrap_or(false)).count();
            Ok(ok(json!({"dry_run": dry_run, "global": global, "harnesses": reports}),
                  format!("installed into {} harness(es), {} action(s) changed", targets.len(), changed)))
        }
        HarnessCmd::Uninstall { harness, global } => {
            let targets: Vec<crate::harness::Harness> = match harness.as_deref() {
                None | Some("all") => crate::harness::registry()?,
                Some(id) => vec![crate::harness::by_id(id)?],
            };
            let mut reports = vec![];
            for h in &targets { reports.push(crate::harness::uninstall_one(h, &project, *global)?); }
            Ok(ok(json!({"harnesses": reports}), format!("uninstalled from {} harness(es)", targets.len())))
        }
        HarnessCmd::Doctor { harness, global } => {
            let targets: Vec<crate::harness::Harness> = match harness.as_deref() {
                None | Some("all") => crate::harness::registry()?,
                Some(id) => vec![crate::harness::by_id(id)?],
            };
            let v: Vec<Value> = targets.iter().map(|h| crate::harness::doctor_one(h, &project, *global)).collect();
            let ready = v.iter().filter(|d| d.get("skill_installed").and_then(|x| x.as_bool()).unwrap_or(false)).count();
            Ok(ok(json!({"harnesses": v}), format!("{ready}/{} harness(es) have the skill installed", v.len())))
        }
        HarnessCmd::Catalog { out } => {
            let cat = crate::harness::catalog();
            let text = serde_json::to_string_pretty(&cat)?;
            match out {
                Some(p) => { std::fs::write(p, &text)?; Ok(ok(json!({"written": p.display().to_string()}), format!("catalog written to {}", p.display()))) }
                None => { println!("{text}"); Ok(ok(json!({"skills": 1}), "catalog to stdout")) }
            }
        }
        HarnessCmd::Matrix { out } => {
            let md = crate::harness::matrix_markdown()?;
            match out {
                Some(p) => { std::fs::write(p, &md)?; Ok(ok(json!({"written": p.display().to_string()}), format!("matrix written to {}", p.display()))) }
                None => { print!("{md}"); Ok(ok(json!({"bytes": md.len()}), "matrix to stdout")) }
            }
        }
    }
}

fn setup_cmd(_st: &Store, cli: &Cli, global: bool, dry_run: bool) -> Result<Out> {
    let project = std::env::current_dir()?;
    let detected = crate::harness::detect(&project);
    let found: Vec<_> = detected.iter().filter(|d| d.detected).map(|d| d.id.clone()).collect();
    let opts = crate::harness::InstallOpts { project: &project, db_path: harness_db_env(cli),
        global, dry_run };
    let reg = crate::harness::registry()?;
    let mut reports = vec![];
    for id in &found {
        if let Some(h) = reg.iter().find(|h| &h.id == id) {
            reports.push(crate::harness::install_one(h, &opts)?);
        }
    }
    if !found.iter().any(|f| f == "muse-code") {
        // Universal fallback: project skill + AGENTS.md rules only — no
        // harness-specific files (e.g. .muse/mcp.json) are created.
        let skill_dir = project.join(".agents/skills/selfheal");
        let skill_changed = crate::harness::write_skill(&skill_dir, dry_run)?;
        let agents_md = project.join("AGENTS.md");
        let rules_changed = crate::harness::append_rules_block(&agents_md, dry_run)?;
        reports.push(json!({"universal": true,
            "actions": [
                {"kind": "skill", "path": skill_dir.display().to_string(), "changed": skill_changed},
                {"kind": "rules", "path": agents_md.display().to_string(), "changed": rules_changed}]}));
    }
    let doctor: Vec<Value> = reg.iter().filter(|h| found.contains(&h.id))
        .map(|h| crate::harness::doctor_one(h, &project, global)).collect();
    Ok(ok(json!({"detected": found, "installed": reports, "doctor": doctor, "dry_run": dry_run}),
          format!("setup: {} detected, {} installed", detected.iter().filter(|d| d.detected).count(), reports.len())))
}

fn hook_cmd(st: &Store, harness: &str) -> Result<Out> {
    use std::io::Read;
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let _ = raw.trim();
    let verified_fps = st.verified_trigger_fps();
    let latest_failed = st.list_logs(None, Some("FAILED"), 50, 0)?.into_iter()
        .find(|l| !l.fingerprint.is_empty() && !verified_fps.contains(&l.fingerprint));
    let Some(log) = latest_failed else {
        return Ok(ok(json!({"surfaced": false}), "hook: no recent failures"));
    };
    let fresh = parse_epoch(&log.created_at)
        .map(|t| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64 - t).unwrap_or(i64::MAX) < 300)
        .unwrap_or(false);
    if !fresh {
        return Ok(ok(json!({"surfaced": false, "reason": "latest failure is stale"}), "hook: stale failure ignored"));
    }
    let msg = format!("selfheal: tool '{}' failed (log #{}, fingerprint {}). Heal it: `selfheal heal prompt --log {}` then propose+verify — or `selfheal heal auto-fix --log {}`.",
        log.tool_name, log.id, &log.fingerprint[..log.fingerprint.len().min(12)], log.id, log.id);
    let payload = match harness {
        "claude-code" | "claude" => json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": msg}}),
        "cursor" => json!({"additional_context": msg}),
        _ => json!({"additionalContext": msg, "message": msg}),
    };
    println!("{payload}");
    Ok(ok(json!({"surfaced": true, "log_id": log.id}), "hook: surfaced healing guidance"))
}
