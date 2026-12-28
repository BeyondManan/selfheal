//! MCP stdio server (JSON-RPC 2.0, line-delimited). Harnesses with MCP
//! support get typed tools; harnesses without it use the CLI + SKILL.md.
//! Both surfaces share the same store, sandbox, and healing gates.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::Path;

use crate::healer;
use crate::model::*;
use crate::sandbox;
use crate::store::Store;

pub fn tool_names() -> Vec<&'static str> {
    vec!["selfheal_doctor", "selfheal_list_agents", "selfheal_create_agent",
         "selfheal_list_tools", "selfheal_add_tool", "selfheal_run_tool",
         "selfheal_list_logs", "selfheal_get_log", "selfheal_heal_prompt",
         "selfheal_heal_propose", "selfheal_heal_verify", "selfheal_heal_revert",
         "selfheal_search_memory", "selfheal_stats", "selfheal_bugs",
         "selfheal_report", "selfheal_heal_auto_fix", "selfheal_handoff_add", "selfheal_handoff_claim",
         "selfheal_board_post", "selfheal_board_list"]
}

fn obj(props: &[(&str, &str, &str)]) -> Value {
    // (name, type, description) triples -> JSON schema object
    let mut m = serde_json::Map::new();
    for (n, t, d) in props {
        m.insert(n.to_string(), json!({"type": t, "description": d}));
    }
    json!({"type": "object", "properties": m})
}

fn tool_required(name: &str) -> Vec<&'static str> {
    match name {
        "selfheal_create_agent" => vec!["name"],
        "selfheal_list_tools" => vec!["agent"],
        "selfheal_add_tool" => vec!["agent", "name", "code"],
        "selfheal_run_tool" => vec!["agent", "tool"],
        "selfheal_get_log" => vec!["id"],
        "selfheal_heal_prompt" => vec!["log_id"],
        "selfheal_heal_propose" => vec!["patch_code"],
        "selfheal_heal_verify" => vec!["patch_id"],
        "selfheal_heal_revert" => vec!["patch_id"],
        "selfheal_search_memory" => vec!["query"],
        "selfheal_handoff_add" => vec!["from", "to"],
        "selfheal_handoff_claim" => vec!["agent"],
        "selfheal_board_post" => vec!["author", "topic", "body"],
        "selfheal_heal_auto_fix" => vec!["log_id"],
        _ => vec![],
    }
}

fn tool_defs() -> Value {
    let t = |name: &str, desc: &str, schema: Value| json!({"name": name, "description": desc, "inputSchema": schema});
    let mut defs = json!({"tools": [
        t("selfheal_doctor", "Health check: python, db, log hash-chain.", obj(&[])),
        t("selfheal_list_agents", "List agents with their tools.", obj(&[])),
        t("selfheal_create_agent", "Create an agent persona.", obj(&[("name", "string", "unique name"), ("system_prompt", "string", "persona prompt"), ("model", "string", "informational model label"), ("capabilities", "string", "comma-separated capabilities")])),
        t("selfheal_list_tools", "List an agent's tools (id, name, runtime, version, params).", obj(&[("agent", "string", "agent id or name")])),
        t("selfheal_add_tool", "Add a tool. Python code must define def <name>(...). Shell code reads args JSON from stdin.", obj(&[("agent", "string", "agent id or name"), ("name", "string", "tool name"), ("description", "string", "what it does"), ("runtime", "string", "python|shell|builtin"), ("code", "string", "source")])),
        t("selfheal_run_tool", "Execute a tool in the sandbox; logged with strike tracking. 3 consecutive failures => healing required.", obj(&[("agent", "string", "agent"), ("tool", "string", "tool name or id"), ("args", "object", "call arguments"), ("thoughts", "string", "agent reasoning before call"), ("prompt", "string", "original user prompt"), ("timeout", "integer", "seconds"), ("cache", "boolean", "use call cache")])),
        t("selfheal_list_logs", "Recent execution logs.", obj(&[("agent", "string", "filter by agent"), ("status", "string", "SUCCESS|FAILED"), ("limit", "integer", "max rows")])),
        t("selfheal_get_log", "One execution log by id.", obj(&[("id", "integer", "log id")])),
        t("selfheal_heal_prompt", "Build the surgical healer prompt (system+user) for a failed log, with patch-memory context.", obj(&[("log_id", "integer", "failed log id")])),
        t("selfheal_heal_propose", "Validate patched code (AST, dangerous patterns, signature) and optionally apply it as a PENDING patch.", obj(&[("log_id", "integer", "triggering log"), ("patch_code", "string", "corrected code or fenced block"), ("apply", "boolean", "apply if valid"), ("whole", "boolean", "whole-file instead of surgical splice"), ("tool", "string", "tool when no log_id"), ("agent", "string", "agent for tool name")])),
        t("selfheal_heal_verify", "Re-run the original failing call; VERIFIED on success, REJECTED + revert on failure.", obj(&[("patch_id", "integer", "pending patch"), ("args", "object", "override args"), ("fuzz", "integer", "fuzz-gate cases"), ("timeout", "integer", "seconds")])),
        t("selfheal_heal_revert", "Revert a tool to a patch's previous code.", obj(&[("patch_id", "integer", "patch")])),
        t("selfheal_search_memory", "Search patch memory (past failures/fixes) by error text.", obj(&[("query", "string", "error text"), ("limit", "integer", "max hits")])),
        t("selfheal_stats", "Workspace counters.", obj(&[])),
        t("selfheal_bugs", "Deduped bug fingerprints across all failures.", obj(&[("agent", "string", "filter by agent")])),
        t("selfheal_report", "Healing analytics: per-tool failure/verify rates, flaky inputs, mean time to heal.", obj(&[("agent", "string", "filter by agent")])),
        t("selfheal_heal_auto_fix", "Try deterministic auto-fix recipes for a failed log; apply=true stores a validated PENDING patch.", obj(&[("log_id", "integer", "failed log"), ("apply", "boolean", "apply if valid"), ("whole", "boolean", "whole-file instead of surgical splice"), ("tool", "string", "tool when no log_id"), ("agent", "string", "agent for tool name")])),
        t("selfheal_handoff_add", "Enqueue a handoff for another agent." , obj(&[("from", "string", "sender"), ("to", "string", "receiver or *"), ("kind", "string", "task kind"), ("payload", "object", "json payload"), ("log_id", "integer", "related log")])),
        t("selfheal_handoff_claim", "Claim the oldest pending handoff for an agent (optional kind filter).", obj(&[("agent", "string", "claiming agent"), ("kind", "string", "optional kind filter")])),
        t("selfheal_board_post", "Post to the shared multi-agent blackboard.", obj(&[("author", "string", "agent name"), ("topic", "string", "topic"), ("body", "string", "note text"), ("log_id", "integer", "related log")])),
        t("selfheal_board_list", "List blackboard posts (newest first).", obj(&[("topic", "string", "optional topic filter"), ("limit", "integer", "max posts")])),
    ]});
    if let Some(tools) = defs.get_mut("tools").and_then(|v| v.as_array_mut()) {
        for tool in tools.iter_mut() {
            let name = tool.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let req = tool_required(&name);
            if let Some(schema) = tool.get_mut("inputSchema").and_then(|v| v.as_object_mut()) {
                schema.insert("required".into(), json!(req));
            }
        }
    }
    defs

}

fn call_tool(st: &Store, name: &str, a: &Value) -> Result<Value> {
    let gs = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let gi = |k: &str, d: i64| a.get(k).and_then(|v| v.as_i64()).unwrap_or(d);
    match name {
        "selfheal_doctor" => {
            let mut v = crate::app::doctor_value(st, false)?;
            if let Some(m) = v.as_object_mut() {
                m.insert("python".into(), json!(sandbox::python_bin()));
                m.insert("stats".into(), st.stats()?);
            }
            Ok(v)
        }
        "selfheal_stats" => st.stats(),
        "selfheal_list_agents" => {
            let mut out = vec![];
            for ag in st.list_agents()? {
                let tools: Vec<Value> = st.list_tools(ag.id)?.iter().map(|t| json!({
                    "id": t.id, "name": t.name, "runtime": t.runtime.as_str(), "version": t.version})).collect();
                out.push(json!({"id": ag.id, "name": ag.name, "system_prompt": ag.system_prompt,
                                "capabilities": ag.capabilities, "tool_count": tools.len(), "tools": tools}));
            }
            Ok(json!(out))
        }
        "selfheal_create_agent" => Ok(json!(st.create_agent_full(&gs("name"), &gs("system_prompt"), &gs("model"), &gs("capabilities"))?)),
        "selfheal_list_tools" => {
            let ag = st.resolve_agent(&gs("agent"))?.ok_or_else(|| anyhow::anyhow!("agent not found"))?;
            Ok(json!(st.list_tools(ag.id)?.iter().map(|t| json!({
                "id": t.id, "name": t.name, "description": t.description, "runtime": t.runtime.as_str(),
                "version": t.version, "is_active": t.is_active,
                "params": healer::naive_params(&t.code, &t.name)})).collect::<Vec<_>>()))
        }
        "selfheal_add_tool" => {
            let ag = st.resolve_agent(&gs("agent"))?.ok_or_else(|| anyhow::anyhow!("agent not found"))?;
            let rt = Runtime::parse(&gs("runtime")).unwrap_or(Runtime::Python);
            let name = gs("name"); let code = gs("code");
            if !healer::valid_tool_name(&name) { anyhow::bail!("invalid tool name '{name}'"); }
            if code.len() > sandbox::MAX_CODE_BYTES { anyhow::bail!("code exceeds {} bytes", sandbox::MAX_CODE_BYTES); }
            match rt {
                Runtime::Python => {
                    if healer::function_range(&code, &name).is_none() {
                        anyhow::bail!("python tool code must define `def {name}(...)`");
                    }
                    let (checks, _) = sandbox::validate_python(&code, &name);
                    if !healer::all_passed(&checks) {
                        anyhow::bail!("validation failed: {:?}", checks.iter().filter(|c| !c.passed).collect::<Vec<_>>());
                    }
                }
                Runtime::Shell => {
                    if std::env::var("SELFHEAL_ALLOW_SHELL").map(|v| v != "1").unwrap_or(true) {
                        anyhow::bail!("shell tools via MCP require SELFHEAL_ALLOW_SHELL=1 on the server (CLI tool add always works)");
                    }
                }
                Runtime::Builtin => {}
            }
            let t = st.create_tool(ag.id, &name, &gs("description"), rt, &code)?;
            Ok(json!({"id": t.id, "name": t.name, "version": t.version}))
        }
        "selfheal_run_tool" => {
            let ag = st.resolve_agent(&gs("agent"))?.ok_or_else(|| anyhow::anyhow!("agent not found"))?;
            let tool = st.resolve_tool(Some(ag.id), &gs("tool"))?.ok_or_else(|| anyhow::anyhow!("tool not found"))?;
            if !tool.is_active { anyhow::bail!("tool '{}' is inactive", tool.name); }
            let args = a.get("args").cloned().unwrap_or(json!({}));
            let thoughts = a.get("thoughts").and_then(|v| v.as_str()).map(|s| s.to_string());
            let prompt = a.get("prompt").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
            let timeout = (gi("timeout", 10)).clamp(1, 120) as u64;
            let cache = a.get("cache").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut ev = vec![];
            let (log, ok) = crate::app::execute_tool_opts(st, &ag, &tool, &args, thoughts, prompt, timeout, &mut ev, cache);
            Ok(json!({"ok": ok, "log": log, "events": ev,
                      "healing_required": log.strikes >= FAILURE_THRESHOLD}))
        }
        "selfheal_list_logs" => {
            let aid = if gs("agent").is_empty() { None } else { st.resolve_agent(&gs("agent"))?.map(|x| x.id) };
            let status = a.get("status").and_then(|v| v.as_str());
            Ok(json!(st.list_logs(aid, status, gi("limit", 50), 0)?))
        }
        "selfheal_get_log" => Ok(json!(st.get_log(gi("id", 0))?)),
        "selfheal_heal_prompt" => {
            let id = gi("log_id", 0);
            let l = st.get_log(id)?.ok_or_else(|| anyhow::anyhow!("log not found"))?;
            let tool = l.tool_id.and_then(|tid| st.get_tool(tid).ok().flatten())
                .ok_or_else(|| anyhow::anyhow!("tool deleted"))?;
            let code = if l.code_snapshot.is_empty() { tool.code.clone() } else { l.code_snapshot.clone() };
            let analysis = healer::analyze_error(l.error.as_deref().unwrap_or(""), &code);
            let rag = st.search_memory(l.error.as_deref().unwrap_or(""), 3).unwrap_or_default();
            let (sys, user) = healer::build_healer_prompt(&tool.name, tool.runtime, &analysis, &code,
                l.thoughts.as_deref().unwrap_or(""), &healer::build_rag_context(&rag));
            Ok(json!({"system_prompt": sys, "user_prompt": user, "error_analysis": analysis,
                      "tool": tool.name, "tool_id": tool.id, "log_id": l.id, "memory_hits": rag.len()}))
        }
        "selfheal_heal_propose" => {
            let raw = gs("patch_code");
            if raw.len() > sandbox::MAX_CODE_BYTES * 2 { anyhow::bail!("patch_code too large"); }
            let (tool, trigger, trigger_log_id) = if gi("log_id", 0) > 0 {
                let l = st.get_log(gi("log_id", 0))?.ok_or_else(|| anyhow::anyhow!("log not found"))?;
                let tool = l.tool_id.and_then(|tid| st.get_tool(tid).ok().flatten())
                    .ok_or_else(|| anyhow::anyhow!("tool deleted"))?;
                (tool, l.error.clone().unwrap_or_default(), Some(l.id))
            } else if !gs("tool").is_empty() {
                let aid = if gs("agent").is_empty() { None } else { st.resolve_agent(&gs("agent"))?.map(|a| a.id) };
                let tool = st.resolve_tool(aid, &gs("tool"))?.ok_or_else(|| anyhow::anyhow!("tool not found"))?;
                let last = st.last_failed_log_for_tool(tool.id)?;
                (tool.clone(), last.as_ref().and_then(|l| l.error.clone()).unwrap_or_default(),
                 last.map(|l| l.id))
            } else { anyhow::bail!("provide log_id, or tool (+agent)"); };
            let (parsed, _) = healer::parse_patched_code(&raw, &tool.name);
            if parsed.is_empty() { anyhow::bail!("no code found in patch_code (prose rejected)"); }
            let parsed_src = parsed.clone();
            let whole = a.get("whole").and_then(|v| v.as_bool()).unwrap_or(false);
            let new_code = if tool.runtime == Runtime::Python && !whole {
                healer::replace_function_in_code(&tool.code, &tool.name, &parsed).unwrap_or(parsed)
            } else { parsed };
            if new_code.len() > sandbox::MAX_CODE_BYTES { anyhow::bail!("patched code exceeds {} bytes", sandbox::MAX_CODE_BYTES); }
            let (checks, _) = healer::validate_patch_with_source(&new_code, &parsed_src, tool.runtime, &tool.name, Some(&tool.code));
            let passed = healer::all_passed(&checks);
            let apply = a.get("apply").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut payload = json!({"validated": passed, "checks": checks,
                                     "diff": healer::unified_diff(&tool.code, &new_code)});
            if passed && apply {
                if tool.runtime == Runtime::Shell {
                    anyhow::bail!("shell patch apply via MCP refused: use CLI `heal propose --trust-shell`");
                }
                let pid = crate::app::apply_patch_record_full(st, &tool, &new_code, &raw, &trigger, trigger_log_id)?;
                payload["patch_id"] = json!(pid);
                payload["applied"] = json!(true);
            }
            Ok(payload)
        }
        "selfheal_heal_verify" => {
            let args_override = a.get("args").cloned();
            let timeout = (gi("timeout", 10)).clamp(1, 120) as u64;
            let fuzz = (gi("fuzz", 0)).clamp(0, 500) as usize;
            let out = crate::app::verify_patch_core(st, gi("patch_id", 0), args_override, timeout, fuzz)?;
            Ok(out.0)
        }
        "selfheal_heal_revert" => {
            let p = st.get_patch(gi("patch_id", 0))?.ok_or_else(|| anyhow::anyhow!("patch not found"))?;
            st.set_tool_code(p.tool_id, &p.old_code, false)?;
            if p.status == "PENDING" { st.set_patch_status(p.id, "REJECTED", None)?; }
            Ok(json!({"reverted": true, "tool": p.tool_name}))
        }
        "selfheal_search_memory" => Ok(json!(st.search_memory(&gs("query"), gi("limit", 5))?)),
        "selfheal_bugs" => {
            let aid = if gs("agent").is_empty() { None } else { st.resolve_agent(&gs("agent"))?.map(|a| a.id) };
            Ok(json!(crate::app::bugs_list(st, aid)?))
        }
        "selfheal_report" => {
            let aid = if gs("agent").is_empty() { None } else { st.resolve_agent(&gs("agent"))?.map(|a| a.id) };
            crate::app::build_report(st, aid)
        }
        "selfheal_heal_auto_fix" => {
            let out = crate::app::heal_auto_fix(st, gi("log_id", 0),
                a.get("apply").and_then(|v| v.as_bool()).unwrap_or(false))?;
            Ok(out.0)
        }
        "selfheal_handoff_add" => {
            let id = st.handoff_add(&gs("from"), &gs("to"), &gs("kind"), a.get("payload").unwrap_or(&serde_json::Value::Null),
                a.get("log_id").and_then(|v| v.as_i64()))?;
            Ok(json!({"id": id, "status": "PENDING"}))
        }
        "selfheal_handoff_claim" => Ok(json!({"claimed": st.handoff_claim(&gs("agent"),
            a.get("kind").and_then(|v| v.as_str()))?})),
        "selfheal_board_post" => {
            if let Some(lid) = a.get("log_id").and_then(|v| v.as_i64()) {
                if st.get_log(lid)?.is_none() { anyhow::bail!("log {lid} not found"); }
            }
            let id = st.board_post(&gs("author"), &gs("topic"), &gs("body"),
                a.get("log_id").and_then(|v| v.as_i64()))?;
            Ok(json!({"id": id}))
        }
        "selfheal_board_list" => Ok(json!(st.board_list(
            a.get("topic").and_then(|v| v.as_str()), gi("limit", 50))?)),
        other => Err(anyhow::anyhow!("unknown tool '{other}'")),
    }
}

fn handle_rpc(st: &Store, req: &Value) -> Option<Value> {
    let id = req.get("id")?.clone();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rpc_result(st, req)));
    Some(match caught {
        Ok(Ok(v)) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
        Ok(Err(e)) => {
            let msg = format!("{e:#}");
            let code = if msg.starts_with("method not found") { -32601 }
                else if msg.contains("unknown prompt") || msg.contains("unknown resource") || msg.contains("not found") { -32602 }
                else { -32603 };
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
        }
        Err(_) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "internal error (panic caught)"}}),
    })
}

fn rpc_result(st: &Store, req: &Value) -> Result<Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let result: Result<Value> = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}, "prompts": {}, "resources": {}},
            "serverInfo": {"name": "selfheal", "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tool_defs()),
        "tools/call" => {
            let name = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or("");
            let args = req.pointer("/params/arguments").cloned().unwrap_or(json!({}));
            match call_tool(st, name, &args) {
                Ok(v) => Ok(json!({"content": [{"type": "text", "text": serde_json::to_string(&v)?}], "isError": false})),
                Err(e) => Ok(json!({"content": [{"type": "text", "text": format!("error: {e:#}")}], "isError": true})),
            }
        }
        "prompts/list" => Ok(json!({"prompts": [
            {"name": "selfheal_heal", "description": "Build the surgical healer prompt for a failed log",
             "arguments": [{"name": "log_id", "description": "failed execution log id", "required": true}]},
            {"name": "selfheal_report", "description": "Summarise healing analytics (per-tool rates, flaky inputs)", "arguments": []},
        ]})),
        "prompts/get" => {
            let name = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or("");
            match name {
                "selfheal_heal" => {
                    let log_id = req.pointer("/params/arguments/log_id")
                        .and_then(|v| v.as_str()).and_then(|s| s.parse::<i64>().ok())
                        .or_else(|| req.pointer("/params/arguments/log_id").and_then(|v| v.as_i64()))
                        .unwrap_or(0);
                    let v = call_tool(st, "selfheal_heal_prompt", &json!({"log_id": log_id}))?;
                    Ok(json!({"description": "selfheal healer prompt",
                        "messages": [
                            {"role": "user", "content": {"type": "text", "text": format!("SYSTEM:\n{}\n\nUSER:\n{}",
                                v.get("system_prompt").and_then(|x| x.as_str()).unwrap_or(""),
                                v.get("user_prompt").and_then(|x| x.as_str()).unwrap_or(""))}}]}))
                }
                "selfheal_report" => {
                    let v = crate::app::build_report(st, None)?;
                    Ok(json!({"description": "selfheal report",
                        "messages": [{"role": "user", "content": {"type": "text",
                            "text": serde_json::to_string_pretty(&v)?}}]}))
                }
                other => Err(anyhow::anyhow!("unknown prompt '{other}'")),
            }
        }
        "resources/list" => Ok(json!({"resources": [
            {"uri": "selfheal://report", "name": "healing-report", "mimeType": "application/json"},
            {"uri": "selfheal://bugs", "name": "bug-fingerprints", "mimeType": "application/json"},
            {"uri": "selfheal://stats", "name": "workspace-stats", "mimeType": "application/json"},
        ]})),
        "resources/read" => {
            let uri = req.pointer("/params/uri").and_then(|v| v.as_str()).unwrap_or("");
            let v: Result<Value> = match uri {
                "selfheal://report" => crate::app::build_report(st, None),
                "selfheal://bugs" => Ok(json!(crate::app::bugs_list(st, None)?)),
                "selfheal://stats" => st.stats(),
                other => Err(anyhow::anyhow!("unknown resource '{other}'")),
            };
            Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json",
                                    "text": serde_json::to_string(&v?)?}]}))
        }
        other => Err(anyhow::anyhow!("method not found: {other}")),
    };
    result
}

pub fn serve(db: Option<&Path>) -> Result<()> {
    let st = Store::open(&crate::store::db_path(db))?;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = match line { Ok(l) => l, Err(_) => break };
        if line.trim().is_empty() { continue; }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}))?;
                out.flush()?;
                continue;
            }
        };
        if req.is_array() {
            writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "batch requests not supported"}}))?;
            out.flush()?;
            continue;
        }
        if let Some(resp) = handle_rpc(&st, &req) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Minimal HTTP transport: POST /mcp (JSON-RPC), GET /health.
/// Loopback bind, Host/Origin validation, optional exact Bearer token,
/// 1MiB body cap, bounded concurrency. Exact Content-Length reads.
pub fn serve_http(db: &Path, port: u16, token: Option<&str>, allow_origin: &[String]) -> Result<()> {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("bind 127.0.0.1:{port}"))?;
    eprintln!("selfheal mcp http listening on http://127.0.0.1:{port}/mcp (token {})",
              if token.is_some() { "required" } else { "not set — loopback + Host/Origin checks only; set --token for anything sensitive" });
    let in_flight = Arc::new(AtomicUsize::new(0));
    const MAX_IN_FLIGHT: usize = 32;
    const MAX_BODY: usize = 1 << 20;
    fn respond(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
        let resp = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                           body.len());
        let _ = stream.write_all(resp.as_bytes());
    }
    fn ct_eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() { return false; }
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b) { diff |= x ^ y; }
        diff == 0
    }
    for stream in listener.incoming() {
        let mut stream = match stream { Ok(s) => s, Err(_) => continue };
        if in_flight.load(Ordering::SeqCst) >= MAX_IN_FLIGHT {
            respond(&mut stream, "503 Service Unavailable", "{\"error\":\"too many in-flight requests\"}");
            continue;
        }
        in_flight.fetch_add(1, Ordering::SeqCst);
        let token = token.map(|s| s.to_string());
        let allow_origin: Vec<String> = allow_origin.to_vec();
        let dbp = db.to_path_buf();
        let counter = in_flight.clone();
        std::thread::spawn(move || {
            let _guard = scopeguard(&counter);
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            // read headers until CRLFCRLF (cap 64KiB)
            let mut buf: Vec<u8> = Vec::with_capacity(8192);
            let mut chunk = [0u8; 4096];
            let head_end = loop {
                if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") { break pos + 4; }
                if buf.len() > 65536 { respond(&mut stream, "431 Request Header Fields Too Large", "{\"error\":\"headers too large\"}"); return; }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
            let first = head.lines().next().unwrap_or("").to_string();
            if first.starts_with("GET /health") { respond(&mut stream, "200 OK", "{\"ok\":true}"); return; }
            if !first.starts_with("POST /mcp") {
                respond(&mut stream, "404 Not Found", "{\"error\":\"POST /mcp or GET /health\"}");
                return;
            }
            // Host must be loopback; Origin (if sent) must be loopback too.
            let host_ok = head.lines().any(|l| {
                let Some((k, v)) = l.split_once(':') else { return false };
                if !k.trim().eq_ignore_ascii_case("host") { return false; }
                let v = v.trim();
                v.starts_with("127.0.0.1") || v.starts_with("localhost") || v.starts_with("[::1]")
            });
            if !host_ok { respond(&mut stream, "403 Forbidden", "{\"error\":\"bad Host header\"}"); return; }
            // Any Origin header is rejected unless explicitly allowlisted (browser CSRF).
            let origin_bad = head.lines().filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("origin") { Some(v.trim().to_string()) } else { None }
            }).any(|v| !allow_origin.iter().any(|a| a == &v));
            if origin_bad { respond(&mut stream, "403 Forbidden", "{\"error\":\"Origin not allowlisted\"}"); return; }
            if let Some(tok) = &token {
                let auth_ok = head.lines().any(|l| {
                    let Some((k, v)) = l.split_once(':') else { return false };
                    if !k.trim().eq_ignore_ascii_case("authorization") { return false; }
                    let v = v.trim();
                    if v.len() > 7 && v[..7].eq_ignore_ascii_case("bearer ") {
                        ct_eq(v[7..].trim().as_bytes(), tok.as_bytes())
                    } else { false }
                });
                if !auth_ok { respond(&mut stream, "401 Unauthorized", "{\"error\":\"bad bearer token\"}"); return; }
            }
            // JSON-RPC POSTs must declare their media type.
            let ct_ok = head.lines().filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-type") { Some(v.trim().to_string()) } else { None }
            }).any(|v| v.split(';').next().map(|m| m.trim().eq_ignore_ascii_case("application/json")).unwrap_or(false));
            if !ct_ok { respond(&mut stream, "415 Unsupported Media Type", "{\"error\":\"Content-Type: application/json required\"}"); return; }
            let content_length: usize = head.lines().filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") { v.trim().parse().ok() } else { None }
            }).next().unwrap_or(0);
            if content_length > MAX_BODY {
                respond(&mut stream, "413 Payload Too Large", "{\"error\":\"body exceeds 1MiB cap\"}");
                return;
            }
            let mut body: Vec<u8> = buf[head_end..].to_vec();
            while body.len() < content_length {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                }
            }
            body.truncate(content_length);
            let Ok(store) = Store::open(&dbp) else {
                respond(&mut stream, "500 Internal Server Error", "{\"error\":\"db open failed\"}");
                return;
            };
            let req: Value = match serde_json::from_str(&String::from_utf8_lossy(&body)) {
                Ok(v) => v,
                Err(_) => { respond(&mut stream, "400 Bad Request", "{\"error\":\"invalid json\"}"); return; }
            };
            if req.is_array() {
                respond(&mut stream, "400 Bad Request", "{\"error\":\"batch not supported\"}");
                return;
            }
            match handle_rpc(&store, &req) {
                Some(resp) => respond(&mut stream, "200 OK", &resp.to_string()),
                None => respond(&mut stream, "202 Accepted", "{}"),
            }
        });
    }
    Ok(())
}

struct ScopeGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);
fn scopeguard(c: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> ScopeGuard { ScopeGuard(c.clone()) }
impl Drop for ScopeGuard {
    fn drop(&mut self) { self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst); }
}
fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

