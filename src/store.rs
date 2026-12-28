//! SQLite store (WAL, embedded). Replaces Postgres + ChromaDB with one file:
//! tables for agents/tools/logs/patches plus an FTS5 index over past failures
//! and fixes (BM25-ranked patch memory — instant, offline, zero API keys).
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::*;

pub fn now_iso() -> String {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let s = ms / 1000;
    let (h, mi, sec) = ((s / 3600) % 24, (s / 60) % 60, s % 60);
    let days = (s / 86400) as i64;
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{sec:02}Z")
}

pub fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    hex_encode(&h.finalize())
}
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes { s.push(HEX[(b >> 4) as usize] as char); s.push(HEX[(b & 15) as usize] as char); }
    s
}
/// v2 chain hash: length-prefixed canonical encoding of ALL persisted columns
/// (legacy rows verified against the old pipe-joined payload as fallback).
pub fn chain_hash_v2(prev: &str, fields: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(b"v2|");
    h.update(format!("{}:", prev.len()).as_bytes());
    h.update(prev.as_bytes());
    h.update(b"|");
    for f in fields {
        h.update(format!("{}:", f.len()).as_bytes());
        h.update(f.as_bytes());
        h.update(b";");
    }
    hex_encode(&h.finalize())
}
fn log_fields(agent_id: i64, tool_id: Option<i64>, tool_name: &str, status: &str,
              input: &str, output: &str, error: &str, snap: &str,
              thoughts: &str, prompt: &str, strikes: i64, duration_ms: f64,
              exit_code: i64, created: &str, fp: &str, input_hash: &str) -> Vec<String> {
    vec![agent_id.to_string(), tool_id.map(|v| v.to_string()).unwrap_or_default(),
         tool_name.into(), status.into(), input.into(), output.into(), error.into(), snap.into(),
         thoughts.into(), prompt.into(), strikes.to_string(),
         format!("{:x}", duration_ms.to_bits()), exit_code.to_string(),
         created.into(), fp.into(), input_hash.into()]
}

pub fn db_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit { return p.to_path_buf(); }
    if let Ok(p) = std::env::var("SELFHEAL_DB") { return PathBuf::from(p); }
    #[cfg(windows)]
    {
        if let Ok(v) = std::env::var("LOCALAPPDATA") { return PathBuf::from(v).join("selfheal/selfheal.db"); }
        if let Ok(v) = std::env::var("USERPROFILE") { return PathBuf::from(v).join(".local/share/selfheal/selfheal.db"); }
    }
    if let Ok(x) = std::env::var("XDG_DATA_HOME") {
        return PathBuf::from(x).join("selfheal/selfheal.db");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/share/selfheal/selfheal.db")
}

/// Resolve DB path: explicit --db > --workspace/.selfheal/selfheal.db >
/// $SELFHEAL_DB > $SELFHEAL_WORKSPACE/.selfheal/selfheal.db > XDG default.
pub fn resolve_db_path(explicit: Option<&Path>, workspace: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit { return p.to_path_buf(); }
    if let Some(w) = workspace { return w.join(".selfheal/selfheal.db"); }
    if let Ok(p) = std::env::var("SELFHEAL_DB") {
        if !p.is_empty() { return PathBuf::from(p); }
    }
    if let Ok(w) = std::env::var("SELFHEAL_WORKSPACE") {
        if !w.is_empty() { return PathBuf::from(w).join(".selfheal/selfheal.db"); }
    }
    db_path(None)
}

pub struct Store {
    pub conn: Connection,
    pub path: Option<PathBuf>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).ok(); }
        let conn = Connection::open(path).with_context(|| format!("open db {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if Path::new(path).exists() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
            if let Some(parent) = path.parent() {
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Concurrent agents (DAG threads, watch, MCP) share one WAL file safely.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let st = Store { conn, path: Some(path.to_path_buf()) };
        st.migrate()?;
        Ok(st)
    }
    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agents(
               id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL,
               system_prompt TEXT NOT NULL DEFAULT '', model_override TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS tools(
               id INTEGER PRIMARY KEY, agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
               name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', runtime TEXT NOT NULL DEFAULT 'python',
               code TEXT NOT NULL, original_code TEXT NOT NULL DEFAULT '', is_active INTEGER NOT NULL DEFAULT 1,
               version INTEGER NOT NULL DEFAULT 1, healing_attempts INTEGER NOT NULL DEFAULT 0,
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
               UNIQUE(agent_id, name));
             CREATE INDEX IF NOT EXISTS idx_tools_agent ON tools(agent_id);
             CREATE TABLE IF NOT EXISTS execution_logs(
               id INTEGER PRIMARY KEY, agent_id INTEGER NOT NULL, tool_id INTEGER, tool_name TEXT NOT NULL DEFAULT '',
               input_json TEXT, output_json TEXT, error_text TEXT, code_snapshot TEXT NOT NULL DEFAULT '',
               thoughts TEXT, prompt TEXT, status TEXT NOT NULL, strikes INTEGER NOT NULL DEFAULT 0,
               duration_ms REAL NOT NULL DEFAULT 0, exit_code INTEGER NOT NULL DEFAULT 0,
               prev_hash TEXT NOT NULL DEFAULT '', hash TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_logs_agent ON execution_logs(agent_id, id DESC);
             CREATE TABLE IF NOT EXISTS patch_history(
               id INTEGER PRIMARY KEY, tool_id INTEGER NOT NULL REFERENCES tools(id) ON DELETE CASCADE,
               version_before INTEGER NOT NULL DEFAULT 1, old_code TEXT NOT NULL, new_code TEXT NOT NULL,
               healer_response TEXT NOT NULL DEFAULT '', error_trigger TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL DEFAULT 'PENDING', retry_log_id INTEGER, created_at TEXT NOT NULL,
               verified_at TEXT NOT NULL DEFAULT '');
             CREATE INDEX IF NOT EXISTS idx_patches_tool ON patch_history(tool_id, id DESC);
             CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
               content, kind UNINDEXED, ref_id UNINDEXED, tool_name UNINDEXED);
             CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS call_cache(
               key TEXT PRIMARY KEY, tool_id INTEGER NOT NULL, tool_version INTEGER NOT NULL,
               output_json TEXT NOT NULL, created_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS board_posts(
               id INTEGER PRIMARY KEY, author TEXT NOT NULL DEFAULT '', topic TEXT NOT NULL DEFAULT 'general',
               body TEXT NOT NULL, log_id INTEGER, created_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS handoffs(
               id INTEGER PRIMARY KEY, from_agent TEXT NOT NULL DEFAULT '', to_agent TEXT NOT NULL DEFAULT '',
               kind TEXT NOT NULL DEFAULT 'task', payload_json TEXT NOT NULL DEFAULT '{}',
               log_id INTEGER, status TEXT NOT NULL DEFAULT 'PENDING',
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
               claimed_by TEXT NOT NULL DEFAULT '', lease_until TEXT NOT NULL DEFAULT '');
             CREATE INDEX IF NOT EXISTS idx_handoffs_status ON handoffs(status, id);",
        )?;
        // Additive columns for pre-fingerprint databases (serialised across connections).
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let mig = (|s: &Self| -> Result<()> {
        for col in ["fingerprint TEXT NOT NULL DEFAULT ''", "input_hash TEXT NOT NULL DEFAULT ''"] {
            let name = col.split_whitespace().next().unwrap_or("");
            let exists: bool = s.conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('execution_logs') WHERE name=?1",
                params![name], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false);
            if !exists {
                s.conn.execute(&format!("ALTER TABLE execution_logs ADD COLUMN {col}"), [])?;
            }
        }
        s.conn.execute("CREATE INDEX IF NOT EXISTS idx_logs_fp ON execution_logs(fingerprint, id DESC)", [])?;
        let has_caps: bool = s.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('agents') WHERE name='capabilities'",
            [], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false);
        if !has_caps {
            s.conn.execute("ALTER TABLE agents ADD COLUMN capabilities TEXT NOT NULL DEFAULT ''", [])?;
        }
        for col in ["claimed_by TEXT NOT NULL DEFAULT ''", "lease_until TEXT NOT NULL DEFAULT ''"] {
            let name = col.split_whitespace().next().unwrap_or("");
            let exists: bool = s.conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('handoffs') WHERE name=?1",
                params![name], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false);
            if !exists {
                s.conn.execute(&format!("ALTER TABLE handoffs ADD COLUMN {col}"), [])?;
            }
        }
        // Purge stale patch-memory rows: only VERIFIED fixes belong in memory.
        s.conn.execute("DELETE FROM memory_fts WHERE kind='patch' AND ref_id IN (SELECT id FROM patch_history WHERE status!='VERIFIED')", [])?;
        // One-time fingerprint backfill for legacy rows.
        let legacy: Vec<(i64, String, String, String)> = {
            let mut q = s.conn.prepare(
                "SELECT id, tool_name, COALESCE(error_text,''), code_snapshot FROM execution_logs WHERE fingerprint='' AND status='FAILED'")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut seen_fp = std::collections::HashSet::new();
        for (id, tool, err, code) in legacy {
            let fp = crate::healer::fingerprint(&tool, &err, &code);
            s.conn.execute("UPDATE execution_logs SET fingerprint=?2 WHERE id=?1", params![id, fp])?;
            if seen_fp.insert(fp.clone()) {
                let content = format!("fp:{fp} {err} tool={tool}");
                s.conn.execute("INSERT INTO memory_fts(content,kind,ref_id,tool_name) VALUES(?1,'failure',?2,?3)",
                               params![content, id, tool])?;
            }
        }
        for col in ["trigger_log_id INTEGER", "trigger_fp TEXT NOT NULL DEFAULT ''", "verified_at TEXT NOT NULL DEFAULT ''"] {
            let name = col.split_whitespace().next().unwrap_or("");
            let exists: bool = s.conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('patch_history') WHERE name=?1",
                params![name], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false);
            if !exists {
                s.conn.execute(&format!("ALTER TABLE patch_history ADD COLUMN {col}"), [])?;
            }
        }
        {
            let rows: Vec<(i64, String, String, String)> = {
                let mut q = s.conn.prepare(
                    "SELECT p.id, t.name, p.error_trigger, p.old_code FROM patch_history p JOIN tools t ON t.id=p.tool_id WHERE p.trigger_fp=''")?;
                let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                r.collect::<Result<_, _>>()?
            };
            for (pid, tname, trig, old) in rows {
                if trig.is_empty() { continue; }
                let fp = crate::healer::fingerprint(&tname, &trig, &old);
                s.conn.execute("UPDATE patch_history SET trigger_fp=?2 WHERE id=?1", params![pid, fp])?;
            }
        }
        Ok(())
        })(self);
        match mig {
            Ok(()) => self.conn.execute_batch("COMMIT")?,
            Err(e) => { let _ = self.conn.execute_batch("ROLLBACK"); return Err(e); }
        }
        Ok(())
    }

    // ── agents ──────────────────────────────────────────────────────
    pub fn create_agent(&self, name: &str, prompt: &str, model: &str) -> Result<Agent> {
        self.create_agent_full(name, prompt, model, "")
    }
    pub fn create_agent_full(&self, name: &str, prompt: &str, model: &str, capabilities: &str) -> Result<Agent> {
        let t = now_iso();
        self.conn.execute(
            "INSERT INTO agents(name,system_prompt,model_override,capabilities,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",
            params![name, prompt, model, capabilities, t],
        ).with_context(|| format!("agent '{name}' already exists"))?;
        self.get_agent_by_name(name)?.context("agent vanished")
    }
    pub fn get_agent(&self, id: i64) -> Result<Option<Agent>> {
        self.conn.query_row(
            "SELECT id,name,system_prompt,model_override,created_at,updated_at,capabilities FROM agents WHERE id=?1",
            params![id], agent_row).optional().map_err(anyhow::Error::from)
    }
    pub fn get_agent_by_name(&self, name: &str) -> Result<Option<Agent>> {
        self.conn.query_row(
            "SELECT id,name,system_prompt,model_override,created_at,updated_at,capabilities FROM agents WHERE name=?1",
            params![name], agent_row).optional().map_err(anyhow::Error::from)
    }
    /// Resolve `id` ("3") or name ("researcher") to an agent.
    pub fn resolve_agent(&self, who: &str) -> Result<Option<Agent>> {
        if let Ok(id) = who.parse::<i64>() {
            if let Some(a) = self.get_agent(id)? { return Ok(Some(a)); }
        }
        self.get_agent_by_name(who)
    }
    pub fn list_agents(&self) -> Result<Vec<Agent>> {
        let mut q = self.conn.prepare(
            "SELECT id,name,system_prompt,model_override,created_at,updated_at,capabilities FROM agents ORDER BY id")?;
        let rows = q.query_map([], agent_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn delete_agent(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM agents WHERE id=?1", params![id])? > 0)
    }
    pub fn update_agent(&self, id: i64, prompt: Option<&str>, model: Option<&str>, capabilities: Option<&str>) -> Result<Option<Agent>> {
        if let Some(p) = prompt {
            self.conn.execute("UPDATE agents SET system_prompt=?2, updated_at=?3 WHERE id=?1",
                           params![id, p, now_iso()])?;
        }
        if let Some(m) = model {
            self.conn.execute("UPDATE agents SET model_override=?2, updated_at=?3 WHERE id=?1",
                           params![id, m, now_iso()])?;
        }
        if let Some(c) = capabilities {
            self.conn.execute("UPDATE agents SET capabilities=?2, updated_at=?3 WHERE id=?1",
                           params![id, c, now_iso()])?;
        }
        self.get_agent(id)
    }

    // ── tools ───────────────────────────────────────────────────────
    pub fn create_tool(&self, agent_id: i64, name: &str, desc: &str, rt: Runtime, code: &str) -> Result<Tool> {
        if !crate::healer::valid_tool_name(name) {
            anyhow::bail!("invalid tool name '{name}' (must match ^[A-Za-z_][A-Za-z0-9_]*$)");
        }
        let t = now_iso();
        self.conn.execute(
            "INSERT INTO tools(agent_id,name,description,runtime,code,original_code,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?5,?6,?6)",
            params![agent_id, name, desc, rt.as_str(), code, t],
        ).with_context(|| format!("tool '{name}' already exists for this agent"))?;
        self.get_tool_by_name(agent_id, name)?.context("tool vanished")
    }
    pub fn get_tool(&self, id: i64) -> Result<Option<Tool>> {
        self.conn.query_row("SELECT id,agent_id,name,description,runtime,code,original_code,is_active,version,healing_attempts,created_at,updated_at FROM tools WHERE id=?1",
                         params![id], tool_row).optional().map_err(anyhow::Error::from)
    }
    pub fn get_tool_by_name(&self, agent_id: i64, name: &str) -> Result<Option<Tool>> {
        self.conn.query_row("SELECT id,agent_id,name,description,runtime,code,original_code,is_active,version,healing_attempts,created_at,updated_at FROM tools WHERE agent_id=?1 AND name=?2",
                         params![agent_id, name], tool_row).optional().map_err(anyhow::Error::from)
    }
    /// Resolve a tool by numeric id, or by name within an agent.
    pub fn resolve_tool(&self, agent_id: Option<i64>, who: &str) -> Result<Option<Tool>> {
        if let Ok(id) = who.parse::<i64>() {
            if let Some(t) = self.get_tool(id)? {
                if agent_id.map(|a| a == t.agent_id).unwrap_or(true) { return Ok(Some(t)); }
                anyhow::bail!("tool {id} belongs to a different agent");
            }
        }
        if let Some(aid) = agent_id { return self.get_tool_by_name(aid, who); }
        Ok(None)
    }
    pub fn list_tools(&self, agent_id: i64) -> Result<Vec<Tool>> {
        let mut q = self.conn.prepare(
            "SELECT id,agent_id,name,description,runtime,code,original_code,is_active,version,healing_attempts,created_at,updated_at FROM tools WHERE agent_id=?1 ORDER BY name")?;
        let rows = q.query_map(params![agent_id], tool_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn delete_tool(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM tools WHERE id=?1", params![id])? > 0)
    }
    pub fn set_tool_code(&self, id: i64, code: &str, bump_attempts: bool) -> Result<()> {
        if bump_attempts {
            self.conn.execute("UPDATE tools SET code=?2, version=version+1, healing_attempts=healing_attempts+1, updated_at=?3 WHERE id=?1",
                           params![id, code, now_iso()])?;
        } else {
            self.conn.execute("UPDATE tools SET code=?2, version=version+1, updated_at=?3 WHERE id=?1",
                           params![id, code, now_iso()])?;
        }
        Ok(())
    }
    // ── execution logs (hash-chained, tamper-evident) ───────────────
    pub fn log_execution(&self, l: &mut ExecutionLog) -> Result<i64> {
        // BEGIN IMMEDIATE serialises prev-hash read + insert across connections
        // (DAG threads, MCP HTTP) so the chain cannot fork.
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|s: &Self, l: &mut ExecutionLog| -> Result<i64> {
            let prev: String = s.conn.query_row(
                "SELECT hash FROM execution_logs ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
                .unwrap_or_default();
            let fields = log_fields(l.agent_id, l.tool_id, &l.tool_name, &l.status,
                &l.input.to_string(), &l.output.to_string(),
                l.error.as_deref().unwrap_or(""), &l.code_snapshot,
                l.thoughts.as_deref().unwrap_or(""), l.prompt.as_deref().unwrap_or(""),
                l.strikes, l.duration_ms, l.exit_code, &l.created_at, &l.fingerprint, &l.input_hash);
            let hash = chain_hash_v2(&prev, &fields);
            l.hash = hash;
            s.conn.execute(
                "INSERT INTO execution_logs(agent_id,tool_id,tool_name,input_json,output_json,error_text,code_snapshot,thoughts,prompt,status,strikes,duration_ms,exit_code,prev_hash,hash,created_at,fingerprint,input_hash)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
                params![l.agent_id, l.tool_id, l.tool_name, l.input.to_string(), l.output.to_string(),
                        l.error, l.code_snapshot, l.thoughts, l.prompt, l.status, l.strikes,
                        l.duration_ms, l.exit_code, prev, l.hash, l.created_at, l.fingerprint, l.input_hash])?;
            let id = s.conn.last_insert_rowid();
            l.id = id;
            if l.status == "FAILED" && !l.fingerprint.is_empty() {
                let seen: i64 = s.conn.query_row(
                    "SELECT COUNT(*) FROM execution_logs WHERE fingerprint=?1 AND id<?2",
                    params![l.fingerprint, id], |r| r.get(0)).unwrap_or(0);
                if seen == 0 {
                    let content = format!("fp:{} {} tool={}", l.fingerprint, l.error.clone().unwrap_or_default(), l.tool_name);
                    s.conn.execute("INSERT INTO memory_fts(content,kind,ref_id,tool_name) VALUES(?1,'failure',?2,?3)",
                                   params![content, id, l.tool_name])?;
                }
            }
            Ok(id)
        })(self, l);
        match res {
            Ok(id) => { self.conn.execute_batch("COMMIT")?; Ok(id) }
            Err(e) => { let _ = self.conn.execute_batch("ROLLBACK"); Err(e) }
        }
    }
    pub fn get_log(&self, id: i64) -> Result<Option<ExecutionLog>> {
        self.conn.query_row(
            "SELECT id,agent_id,tool_id,tool_name,input_json,output_json,error_text,code_snapshot,thoughts,prompt,status,strikes,duration_ms,exit_code,created_at,hash,fingerprint,input_hash FROM execution_logs WHERE id=?1",
            params![id], log_row).optional().map_err(anyhow::Error::from)
    }
    pub fn list_logs(&self, agent_id: Option<i64>, status: Option<&str>, limit: i64, offset: i64) -> Result<Vec<ExecutionLog>> {
        let limit = limit.clamp(1, 1000); let offset = offset.max(0);
        let mut q = self.conn.prepare(
            "SELECT id,agent_id,tool_id,tool_name,input_json,output_json,error_text,code_snapshot,thoughts,prompt,status,strikes,duration_ms,exit_code,created_at,hash,fingerprint,input_hash FROM execution_logs \
             WHERE (?1 IS NULL OR agent_id=?1) AND (?2 IS NULL OR status=?2) ORDER BY id DESC LIMIT ?3 OFFSET ?4")?;
        let rows = q.query_map(params![agent_id, status, limit, offset], log_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn last_failed_log_for_tool(&self, tool_id: i64) -> Result<Option<ExecutionLog>> {
        self.conn.query_row(
            "SELECT id,agent_id,tool_id,tool_name,input_json,output_json,error_text,code_snapshot,thoughts,prompt,status,strikes,duration_ms,exit_code,created_at,hash,fingerprint,input_hash FROM execution_logs WHERE tool_id=?1 AND status='FAILED' ORDER BY id DESC LIMIT 1",
            params![tool_id], log_row).optional().map_err(anyhow::Error::from)
    }
    pub fn verify_chain(&self) -> Result<(i64, i64)> {
        // (checked, broken) — recomputes v2 hashes (legacy pipe payload accepted
        // per-row for pre-v2 databases), starting from the prune anchor if set.
        let anchor: String = self.conn.query_row(
            "SELECT value FROM meta WHERE key='chain_anchor'", [], |r| r.get(0)).unwrap_or_default();
        let mut q = self.conn.prepare(
            "SELECT id,agent_id,tool_id,tool_name,status,input_json,output_json,error_text,code_snapshot,thoughts,prompt,strikes,duration_ms,exit_code,created_at,fingerprint,input_hash,prev_hash,hash FROM execution_logs ORDER BY id")?;
        let rows = q.query_map([], |r| Ok((
            r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, String>(3)?,
            r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?, r.get::<_, String>(8)?, r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<String>>(10)?, r.get::<_, i64>(11)?, r.get::<_, f64>(12)?,
            r.get::<_, i64>(13)?, r.get::<_, String>(14)?, r.get::<_, String>(15)?,
            r.get::<_, String>(16)?, r.get::<_, String>(17)?, r.get::<_, String>(18)?)))?;
        let (mut checked, mut broken, mut prev) = (0i64, 0i64, anchor);
        for row in rows {
            let (_, aid, tid, tname, status, inp, outp, err, snap, thoughts, prompt,
                 strikes, dur, exit, created, fp, ih, ph, h) = row?;
            if ph != prev { broken += 1; }
            let inp_s = inp.unwrap_or_else(|| "null".into());
            let out_s = outp.unwrap_or_else(|| "null".into());
            let err_s = err.clone().unwrap_or_default();
            let fields = log_fields(aid, tid, &tname, &status, &inp_s, &out_s, &err_s, &snap,
                thoughts.as_deref().unwrap_or(""), prompt.as_deref().unwrap_or(""),
                strikes, dur, exit, &created, &fp, &ih);
            let expect_v2 = chain_hash_v2(&prev, &fields);
            let legacy = sha256_hex(&format!("{prev}|{aid}|{tname}|{status}|{inp_s}|{out_s}|{err_s}|{snap}|{created}"));
            if h != expect_v2 && h != legacy { broken += 1; }
            prev = h;
            checked += 1;
        }
        Ok((checked, broken))
    }
    // ── patches ─────────────────────────────────────────────────────
    pub fn create_patch(&self, p: &Patch) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO patch_history(tool_id,version_before,old_code,new_code,healer_response,error_trigger,status,retry_log_id,created_at,trigger_log_id,trigger_fp)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![p.tool_id, p.version_before, p.old_code, p.new_code, p.healer_response,
                    p.error_trigger, p.status, p.retry_log_id, p.created_at,
                    p.trigger_log_id,
                    if p.trigger_fp.is_empty() { crate::healer::fingerprint(&p.tool_name, &p.error_trigger, &p.old_code) } else { p.trigger_fp.clone() }])?;
        let id = self.conn.last_insert_rowid();
        Ok(id)
    }
    pub fn get_patch(&self, id: i64) -> Result<Option<Patch>> {
        self.conn.query_row(
            "SELECT p.id,p.tool_id,t.name,p.version_before,p.old_code,p.new_code,p.healer_response,p.error_trigger,p.status,p.retry_log_id,p.created_at,p.trigger_log_id,p.trigger_fp,p.verified_at \
             FROM patch_history p JOIN tools t ON t.id=p.tool_id WHERE p.id=?1",
            params![id], patch_row).optional().map_err(anyhow::Error::from)
    }
    pub fn list_patches(&self, tool_id: Option<i64>, status: Option<&str>, limit: i64, offset: i64) -> Result<Vec<Patch>> {
        let mut q = self.conn.prepare(
            "SELECT p.id,p.tool_id,t.name,p.version_before,p.old_code,p.new_code,p.healer_response,p.error_trigger,p.status,p.retry_log_id,p.created_at,p.trigger_log_id,p.trigger_fp,p.verified_at \
             FROM patch_history p JOIN tools t ON t.id=p.tool_id \
             WHERE (?1 IS NULL OR p.tool_id=?1) AND (?2 IS NULL OR p.status=?2) ORDER BY p.id DESC LIMIT ?3 OFFSET ?4")?;
        let rows = q.query_map(params![tool_id, status, limit, offset], patch_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn set_patch_status(&self, id: i64, status: &str, retry_log_id: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE patch_history SET status=?2, retry_log_id=COALESCE(?3,retry_log_id), \
             verified_at=CASE WHEN ?2='VERIFIED' THEN ?4 ELSE verified_at END WHERE id=?1",
            params![id, status, retry_log_id, now_iso()])?;
        if status == "VERIFIED" {
            let seen: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM memory_fts WHERE kind='patch' AND ref_id=?1",
                params![id], |r| r.get(0)).unwrap_or(0);
            if seen == 0 {
                if let Ok(Some(p)) = self.get_patch(id) {
                    let content = format!("fix for tool {}: error={} patch={}", p.tool_name, p.error_trigger, p.new_code);
                    self.conn.execute("INSERT INTO memory_fts(content,kind,ref_id,tool_name) VALUES(?1,'patch',?2,?3)",
                                   params![content, id, p.tool_name])?;
                }
            }
        }
        Ok(())
    }

    // ── patch memory (FTS5 BM25 search) ─────────────────────────────
    pub fn search_memory(&self, query: &str, limit: i64) -> Result<Vec<serde_json::Value>> {
        let limit = limit.clamp(1, 1000);
        // FTS5 MATCH needs a quoted phrase or bare terms; sanitise operators.
        let terms: Vec<String> = query.split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| s.len() > 2)
            .map(|s| format!("\"{s}\""))
            .collect();
        if terms.is_empty() { return Ok(vec![]); }
        let expr = terms.join(" OR ");
        let mut q = self.conn.prepare(
            "SELECT rowid, kind, ref_id, tool_name, content, bm25(memory_fts) AS rank FROM memory_fts \
             WHERE memory_fts MATCH ?1 ORDER BY rank LIMIT ?2")?;
        let rows = q.query_map(params![expr, limit], |r| {
            Ok(serde_json::json!({
                "rowid": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?,
                "ref_id": r.get::<_, i64>(2)?, "tool_name": r.get::<_, String>(3)?,
                "content": r.get::<_, String>(4)?, "rank": r.get::<_, f64>(5)?,
            }))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn stats(&self) -> Result<serde_json::Value> {
        let one = |sql: &str| -> i64 {
            self.conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
        };
        Ok(serde_json::json!({
            "agents": one("SELECT COUNT(*) FROM agents"),
            "tools": one("SELECT COUNT(*) FROM tools"),
            "logs": one("SELECT COUNT(*) FROM execution_logs"),
            "failed_logs": one("SELECT COUNT(*) FROM execution_logs WHERE status='FAILED'"),
            "patches": one("SELECT COUNT(*) FROM patch_history"),
            "verified_patches": one("SELECT COUNT(*) FROM patch_history WHERE status='VERIFIED'"),
            "rejected_patches": one("SELECT COUNT(*) FROM patch_history WHERE status='REJECTED'"),
            "memory_entries": one("SELECT COUNT(*) FROM memory_fts"),
        }))
    }
    pub fn prune_logs(&self, keep: i64) -> Result<usize> {
        // Anchor: hash of the newest deleted row = prev of the oldest retained row.
        let anchor: Option<String> = self.conn.query_row(
            "SELECT hash FROM execution_logs WHERE id NOT IN (SELECT id FROM execution_logs ORDER BY id DESC LIMIT ?1) ORDER BY id DESC LIMIT 1",
            params![keep], |r| r.get(0)).optional().map_err(anyhow::Error::from)?;
        let doomed: Vec<i64> = {
            let mut q = self.conn.prepare("SELECT id FROM execution_logs WHERE id NOT IN (SELECT id FROM execution_logs ORDER BY id DESC LIMIT ?1)")?;
            let rows = q.query_map(params![keep], |r| r.get::<_, i64>(0))?;
            rows.collect::<Result<_, _>>().unwrap_or_default()
        };
        let n = self.conn.execute("DELETE FROM execution_logs WHERE id NOT IN (SELECT id FROM execution_logs ORDER BY id DESC LIMIT ?1)",
                           params![keep])?;
        for chunk in doomed.chunks(500) {
            let marks = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!("DELETE FROM memory_fts WHERE kind='failure' AND ref_id IN ({marks})");
            let params: Vec<&dyn rusqlite::ToSql> = chunk.iter().map(|i| i as &dyn rusqlite::ToSql).collect();
            let _ = self.conn.execute(&sql, rusqlite::params_from_iter(params.iter().copied()));
        }
        match anchor {
            Some(a) => { self.conn.execute(
                "INSERT INTO meta(key,value) VALUES('chain_anchor',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![a])?; }
            None => { self.conn.execute("DELETE FROM meta WHERE key='chain_anchor'", [])?; }
        }
        // Cache rows for deleted tools reference versions; harmless, left in place.
        Ok(n)
    }
}

fn agent_row(r: &rusqlite::Row) -> rusqlite::Result<Agent> {
    Ok(Agent { id: r.get(0)?, name: r.get(1)?, system_prompt: r.get(2)?,
               model_override: r.get(3)?, created_at: r.get(4)?, updated_at: r.get(5)?,
               capabilities: r.get(6).unwrap_or_default() })
}
fn tool_row(r: &rusqlite::Row) -> rusqlite::Result<Tool> {
    let rt: String = r.get(4)?;
    let code: String = r.get(5)?;
    Ok(Tool { id: r.get(0)?, agent_id: r.get(1)?, name: r.get(2)?, description: r.get(3)?,
              runtime: Runtime::parse(&rt).unwrap_or(Runtime::Python), code_hash: sha256_hex(&code),
              code, original_code: r.get(6)?, is_active: r.get::<_, i64>(7)? != 0,
              version: r.get(8)?, healing_attempts: r.get(9)?,
              created_at: r.get(10)?, updated_at: r.get(11)? })
}
fn log_row(r: &rusqlite::Row) -> rusqlite::Result<ExecutionLog> {
    let parse = |i: usize| -> rusqlite::Result<serde_json::Value> {
        let s: Option<String> = r.get(i)?;
        Ok(s.and_then(|x| serde_json::from_str(&x).ok()).unwrap_or(serde_json::Value::Null))
    };
    Ok(ExecutionLog {
        id: r.get(0)?, agent_id: r.get(1)?, tool_id: r.get(2)?, tool_name: r.get(3)?,
        input: parse(4)?, output: parse(5)?, error: r.get(6)?, code_snapshot: r.get(7)?,
        thoughts: r.get(8)?, prompt: r.get(9)?, status: r.get(10)?, strikes: r.get(11)?,
        duration_ms: r.get(12)?, exit_code: r.get(13)?, created_at: r.get(14)?, hash: r.get(15)?,
        fingerprint: r.get(16).unwrap_or_default(), input_hash: r.get(17).unwrap_or_default(),
    })
}
fn patch_row(r: &rusqlite::Row) -> rusqlite::Result<Patch> {
    Ok(Patch { id: r.get(0)?, tool_id: r.get(1)?, tool_name: r.get(2)?, version_before: r.get(3)?,
               old_code: r.get(4)?, new_code: r.get(5)?, healer_response: r.get::<_, String>(6)?,
               error_trigger: r.get(7)?, status: r.get(8)?, retry_log_id: r.get(9)?, created_at: r.get(10)?,
               trigger_log_id: r.get(11).ok().flatten(), trigger_fp: r.get(12).unwrap_or_default(),
               verified_at: r.get(13).unwrap_or_default() })
}


impl Store {
    /// Consecutive FAILED logs for a tool sharing one bug fingerprint.
    pub fn consecutive_failures_fp(&self, tool_id: i64, fp: &str) -> Result<i64> {
        let mut q = self.conn.prepare(
            "SELECT status, fingerprint FROM execution_logs WHERE tool_id=?1 ORDER BY id DESC")?;
        let rows = q.query_map(params![tool_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut n = 0;
        for row in rows {
            let (status, f) = row?;
            if status == "CACHED" { continue; }
            if status == "FAILED" && f == fp { n += 1; } else { break; }
        }
        Ok(n)
    }
    pub fn set_tool_active(&self, id: i64, active: bool) -> Result<()> {
        self.conn.execute("UPDATE tools SET is_active=?2, updated_at=?3 WHERE id=?1",
                          params![id, active as i64, now_iso()])?;
        Ok(())
    }
    pub fn distinct_inputs_for_tool(&self, tool_id: i64, limit: i64) -> Result<Vec<serde_json::Value>> {
        let mut q = self.conn.prepare(
            "SELECT input_json FROM execution_logs WHERE tool_id=?1 ORDER BY id DESC LIMIT 500")?;
        let rows = q.query_map(params![tool_id], |r| r.get::<_, Option<String>>(0))?;
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for inp in rows {
            let s = inp?.unwrap_or_else(|| "{}".into());
            if seen.insert(s.clone()) {
                out.push(serde_json::from_str(&s).unwrap_or(serde_json::Value::Null));
                if out.len() >= limit as usize { break; }
            }
        }
        Ok(out)
    }
    // ── call cache (key includes tool version, so patches invalidate) ──
    pub fn cache_get(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let v: Option<String> = self.conn.query_row(
            "SELECT output_json FROM call_cache WHERE key=?1", params![key], |r| r.get(0))
            .optional().map_err(anyhow::Error::from)?;
        Ok(v.and_then(|s| serde_json::from_str(&s).ok()))
    }
    pub fn cache_put(&self, key: &str, tool_id: i64, version: i64, output: &serde_json::Value) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO call_cache(key,tool_id,tool_version,output_json,created_at) VALUES(?1,?2,?3,?4,?5)",
            params![key, tool_id, version, output.to_string(), now_iso()])?;
        // Bound growth: evict oldest rows beyond 10k entries (rowid order = insertion order).
        let _ = self.conn.execute(
            "DELETE FROM call_cache WHERE rowid <= (SELECT rowid FROM call_cache ORDER BY rowid DESC LIMIT 1 OFFSET 10000)", []);
        Ok(())
    }
    pub fn cache_stats(&self) -> serde_json::Value {
        let n: i64 = self.conn.query_row("SELECT COUNT(*) FROM call_cache", [], |r| r.get(0)).unwrap_or(0);
        serde_json::json!({"entries": n})
    }
    // ── handoffs (multi-agent queue) ────────────────────────────────
    pub fn handoff_add(&self, from: &str, to: &str, kind: &str, payload: &serde_json::Value, log_id: Option<i64>) -> Result<i64> {
        let t = now_iso();
        self.conn.execute(
            "INSERT INTO handoffs(from_agent,to_agent,kind,payload_json,log_id,status,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,'PENDING',?6,?6)",
            params![from, to, kind, payload.to_string(), log_id, t])?;
        Ok(self.conn.last_insert_rowid())
    }
    pub fn handoff_list(&self, to_agent: Option<&str>, status: Option<&str>, limit: i64) -> Result<Vec<serde_json::Value>> {
        let mut q = self.conn.prepare(
            "SELECT id,from_agent,to_agent,kind,payload_json,log_id,status,created_at,updated_at,claimed_by,lease_until FROM handoffs \
             WHERE (?1 IS NULL OR to_agent=?1 OR to_agent='*') AND (?2 IS NULL OR status=?2) ORDER BY id LIMIT ?3")?;
        let rows = q.query_map(params![to_agent, status, limit], |r| {
            Ok(serde_json::json!({"id": r.get::<_, i64>(0)?, "from_agent": r.get::<_, String>(1)?,
                "to_agent": r.get::<_, String>(2)?, "kind": r.get::<_, String>(3)?,
                "payload": r.get::<_, String>(4).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(serde_json::Value::Null),
                "log_id": r.get::<_, Option<i64>>(5)?, "status": r.get::<_, String>(6)?,
                "created_at": r.get::<_, String>(7)?, "updated_at": r.get::<_, String>(8)?,
                "claimed_by": r.get::<_, String>(9)?, "lease_until": r.get::<_, String>(10)?}))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    /// Atomically claim the oldest PENDING handoff for an agent (or '*').
    pub fn handoff_claim(&self, agent: &str, kind: Option<&str>) -> Result<Option<serde_json::Value>> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|s: &Self| -> Result<Option<serde_json::Value>> {
            let now_s = unix_now();
            let lease_until = iso_from_unix(now_s + 600);
            let next: Option<i64> = s.conn.query_row(
                "SELECT id FROM handoffs WHERE (status='PENDING' OR (status='CLAIMED' AND lease_until!='' AND lease_until<?3)) AND (to_agent=?1 OR to_agent='*') AND (?2 IS NULL OR kind=?2) ORDER BY id LIMIT 1",
                params![agent, kind, now_iso()], |r| r.get(0)).optional()?;
            let Some(id) = next else { return Ok(None) };
            let n = s.conn.execute("UPDATE handoffs SET status='CLAIMED', claimed_by=?3, lease_until=?4, updated_at=?2 WHERE id=?1 AND (status='PENDING' OR lease_until<?2)",
                                   params![id, now_iso(), agent, lease_until])?;
            if n == 0 { return Ok(None) }
            let row = s.conn.query_row(
                "SELECT id,from_agent,to_agent,kind,payload_json,log_id,status,created_at,updated_at,claimed_by,lease_until FROM handoffs WHERE id=?1",
                params![id], |r| Ok(serde_json::json!({"id": r.get::<_, i64>(0)?, "from_agent": r.get::<_, String>(1)?,
                    "to_agent": r.get::<_, String>(2)?, "kind": r.get::<_, String>(3)?,
                    "payload": r.get::<_, String>(4).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or(serde_json::Value::Null),
                    "log_id": r.get::<_, Option<i64>>(5)?, "status": r.get::<_, String>(6)?,
                    "created_at": r.get::<_, String>(7)?, "updated_at": r.get::<_, String>(8)?,
                    "claimed_by": r.get::<_, String>(9)?, "lease_until": r.get::<_, String>(10)?})))?;
            Ok(Some(row))
        })(self);
        match res {
            Ok(v) => { self.conn.execute_batch("COMMIT")?; Ok(v) }
            Err(e) => { let _ = self.conn.execute_batch("ROLLBACK"); Err(e) }
        }
    }
    pub fn handoff_set_status(&self, id: i64, status: &str) -> Result<bool> {
        Ok(self.conn.execute("UPDATE handoffs SET status=?2, updated_at=?3 WHERE id=?1",
                             params![id, status, now_iso()])? > 0)
    }
}

impl Store {
    // ── shared blackboard (multi-agent coordination) ────────────────
    pub fn board_post(&self, author: &str, topic: &str, body: &str, log_id: Option<i64>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO board_posts(author,topic,body,log_id,created_at) VALUES(?1,?2,?3,?4,?5)",
            params![author, topic, body, log_id, now_iso()])?;
        Ok(self.conn.last_insert_rowid())
    }
    pub fn board_list(&self, topic: Option<&str>, limit: i64) -> Result<Vec<serde_json::Value>> {
        let mut q = self.conn.prepare(
            "SELECT id,author,topic,body,log_id,created_at FROM board_posts              WHERE (?1 IS NULL OR topic=?1) ORDER BY id DESC LIMIT ?2")?;
        let rows = q.query_map(params![topic, limit], |r| {
            Ok(serde_json::json!({"id": r.get::<_, i64>(0)?, "author": r.get::<_, String>(1)?,
                "topic": r.get::<_, String>(2)?, "body": r.get::<_, String>(3)?,
                "log_id": r.get::<_, Option<i64>>(4)?, "created_at": r.get::<_, String>(5)?}))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

impl Store {
    pub fn log_for_fingerprint(&self, tool_id: i64, fp: &str) -> Result<Option<ExecutionLog>> {
        self.conn.query_row(
            "SELECT id,agent_id,tool_id,tool_name,input_json,output_json,error_text,code_snapshot,thoughts,prompt,status,strikes,duration_ms,exit_code,created_at,hash,fingerprint,input_hash FROM execution_logs WHERE tool_id=?1 AND status='FAILED' AND fingerprint=?2 ORDER BY id DESC LIMIT 1",
            params![tool_id, fp], log_row).optional().map_err(anyhow::Error::from)
    }
    pub fn bugs_aggregate(&self, agent_id: Option<i64>) -> Result<Vec<serde_json::Value>> {
        let mut q = self.conn.prepare(
            "WITH agg AS (SELECT fingerprint, COUNT(*) AS cnt, MAX(id) AS max_id, MIN(id) AS min_id, MIN(created_at) AS first_seen, MAX(created_at) AS last_seen \
             FROM execution_logs WHERE status='FAILED' AND fingerprint<>'' AND (?1 IS NULL OR agent_id=?1) GROUP BY fingerprint) \
             SELECT a.fingerprint, a.cnt, a.max_id, a.min_id, a.first_seen, a.last_seen, l.tool_name, l.error_text \
             FROM agg a JOIN execution_logs l ON l.id=a.max_id ORDER BY a.cnt DESC, a.max_id DESC")?;
        let rows = q.query_map(params![agent_id], |r| Ok(serde_json::json!({
            "fingerprint": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?,
            "latest_log_id": r.get::<_, i64>(2)?, "first_log_id": r.get::<_, i64>(3)?,
            "first_seen": r.get::<_, String>(4)?,
            "last_seen": r.get::<_, String>(5)?, "tool": r.get::<_, String>(6)?,
            "example_error": r.get::<_, Option<String>>(7)?})))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn bugs_by_prefix(&self, prefix: &str) -> Result<Vec<ExecutionLog>> {
        let mut q = self.conn.prepare(
            "SELECT id,agent_id,tool_id,tool_name,input_json,output_json,error_text,code_snapshot,thoughts,prompt,status,strikes,duration_ms,exit_code,created_at,hash,fingerprint,input_hash FROM execution_logs WHERE fingerprint LIKE ?1 || '%' ORDER BY id DESC LIMIT 1000")?;
        let rows = q.query_map(params![prefix], log_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn verified_trigger_fps(&self) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let Ok(mut q) = self.conn.prepare("SELECT trigger_fp FROM patch_history WHERE status='VERIFIED' AND trigger_fp<>''") else {
            return out;
        };
        if let Ok(rows) = q.query_map([], |r| r.get::<_, String>(0)) {
            for r in rows { if let Ok(v) = r { out.insert(v); } }
        }
        out
    }
    pub fn tool_aggregates(&self, agent_id: Option<i64>) -> Result<Vec<serde_json::Value>> {
        let mut q = self.conn.prepare(
            "SELECT t.id, t.agent_id, t.name, a.name AS agent_name, \
             COUNT(l.id) AS runs, \
             COALESCE(SUM(CASE WHEN l.status='FAILED' THEN 1 ELSE 0 END),0) AS failures, \
             COALESCE(SUM(CASE WHEN l.status IN ('SUCCESS','CACHED') THEN 1 ELSE 0 END),0) AS successes, \
             COALESCE(SUM(l.duration_ms),0) AS dur, \
             (SELECT COUNT(DISTINCT fingerprint) FROM execution_logs f WHERE f.tool_id=t.id AND f.status='FAILED' AND f.fingerprint<>'') AS fps, \
             (SELECT COUNT(*) FROM (SELECT input_hash FROM execution_logs x WHERE x.tool_id=t.id AND x.input_hash<>'' GROUP BY input_hash HAVING COUNT(DISTINCT status)>1)) AS flaky \
             FROM tools t LEFT JOIN execution_logs l ON l.tool_id=t.id JOIN agents a ON a.id=t.agent_id \
             WHERE (?1 IS NULL OR t.agent_id=?1) GROUP BY t.id ORDER BY t.name")?;
        let rows = q.query_map(params![agent_id], |r| Ok(serde_json::json!({
            "tool_id": r.get::<_, i64>(0)?, "agent_id": r.get::<_, i64>(1)?,
            "tool": r.get::<_, String>(2)?, "agent": r.get::<_, String>(3)?,
            "runs": r.get::<_, i64>(4)?, "failures": r.get::<_, i64>(5).unwrap_or(0),
            "successes": r.get::<_, i64>(6).unwrap_or(0),
            "duration_ms_total": r.get::<_, f64>(7)?,
            "fingerprints": r.get::<_, i64>(8)?, "flaky_inputs": r.get::<_, i64>(9)?})))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn patch_counts_by_tool(&self) -> Result<std::collections::HashMap<i64, (i64, i64, i64)>> {
        let mut q = self.conn.prepare(
            "SELECT tool_id, status, COUNT(*) FROM patch_history GROUP BY tool_id, status")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?;
        let mut m: std::collections::HashMap<i64, (i64, i64, i64)> = Default::default();
        for row in rows {
            let (tid, st, n) = row?;
            let e = m.entry(tid).or_default();
            match st.as_str() { "VERIFIED" => e.0 += n, "REJECTED" => e.1 += n, _ => e.2 += n }
        }
        Ok(m)
    }
    pub fn verified_patches_slim(&self) -> Result<Vec<(String, i64, String, String)>> {
        let mut q = self.conn.prepare(
            "SELECT p.trigger_fp, p.tool_id, p.created_at, t.name FROM patch_history p JOIN tools t ON t.id=p.tool_id WHERE p.status='VERIFIED'")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?,
                                           r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn first_failure_by_fp(&self) -> Result<std::collections::HashMap<String, (String, String)>> {
        let mut q = self.conn.prepare(
            "SELECT fingerprint, MIN(created_at), tool_name FROM execution_logs WHERE status='FAILED' AND fingerprint<>'' GROUP BY fingerprint")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let mut m: std::collections::HashMap<String, (String, String)> = Default::default();
        for row in rows { let (fp, created, tn) = row?; m.insert(fp, (created, tn)); }
        Ok(m)
    }
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Format unix seconds as `%Y-%m-%dT%H:%M:%SZ` (civil-from-days algorithm).
pub fn iso_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
