//! Clap command definitions. `--json` is global: every command emits a
//! machine-readable JSON document (agents/scripts) or, without it, a concise
//! human summary. `run`/`plan` always stream NDJSON events.
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "selfheal", version, about = "Harness-native self-healing agent toolkit (no API keys, no server)", long_about = "Deterministic toolkit for AI coding agents: tool registry, sandboxed execution, 3-strike failure detection, surgical healing, verified patches, patch memory. The host agent (you) is the LLM; this binary is the hands.")]
pub struct Cli {
    /// SQLite database path (default: $SELFHEAL_DB or ~/.local/share/selfheal/selfheal.db)
    #[arg(long, global = true)]
    pub db: Option<PathBuf>,
    /// Project workspace dir (db at <dir>/.selfheal/selfheal.db); overrides default, loses to --db
    #[arg(long, global = true)]
    pub workspace: Option<PathBuf>,
    /// Emit JSON instead of human-readable output
    #[arg(long, short = 'j', global = true)]
    pub json: bool,
    /// Sandbox mode: auto (=basic), basic (rlimits+timeout), strict (bwrap/sandbox-exec if available, fail-closed)
    #[arg(long, global = true, default_value = "auto")]
    pub sandbox: String,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Environment + database health check with fix hints (--deep also recomputes the full log hash chain)
    Doctor {
        #[arg(long)] deep: bool,
    },
    /// Initialise the database (optionally seed a demo agent + tools)
    Init {
        #[arg(long)] seed: bool,
    },
    /// Agent personas (name + system prompt + owned tools)
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Self-modifiable tools owned by an agent
    #[command(subcommand)]
    Tool(ToolCmd),
    /// Execute one tool call (logged, sandboxed, strike-tracked)
    Run {
        /// Agent id or name
        #[arg(long)] agent: String,
        /// Tool name or id
        #[arg(long)] tool: String,
        /// JSON args object, or @file, or - for stdin
        #[arg(long, default_value = "{}")] args: String,
        /// Agent reasoning before this call (stored with the log)
        #[arg(long, default_value = "")] thoughts: String,
        /// Original user prompt (stored for later verify/retry)
        #[arg(long, default_value = "")] prompt: String,
        /// Seconds before the tool is killed
        #[arg(long, default_value_t = 10)] timeout: u64,
        /// Reuse persistent call cache (tool+args+version) instead of executing
        #[arg(long)] cache: bool,
    },
    /// Execute a host-authored plan (JSON) emitting NDJSON events; halts with exit 3 when a tool hits 3 consecutive failures
    Plan {
        /// Plan file, or - for stdin. Shape: {"agent":"name","prompt":"...","steps":[{"tool":"t","args":{},"thoughts":"..."}]}
        #[arg(long, default_value = "-")] file: String,
        #[arg(long, default_value_t = 10)] timeout: u64,
        /// Disable the persistent call cache for this plan (default: cache on)
        #[arg(long)] no_cache: bool,
    },
    /// Self-healing: analyze errors, build healer prompts, propose/validate/apply patches, verify by re-execution
    #[command(subcommand)]
    Heal(HealCmd),
    /// Execution logs (hash-chained audit trail)
    #[command(subcommand)]
    Log(LogCmd),
    /// Patch memory search (FTS5/BM25 over past failures and fixes)
    Memory {
        /// Search query (past error text works best)
        query: String,
        #[arg(long, default_value_t = 5)] limit: i64,
    },
    /// Workspace counters
    Stats,
    /// Machine-readable schema of commands, types, events and exit codes (for agents)
    Schema,
    /// Export the whole workspace (agents + tools + patches) as portable JSON
    Export {
        /// Output file (default: stdout)
        #[arg(long)] out: Option<PathBuf>,
    },
    /// Import a previously exported workspace JSON (create-or-update by name)
    Import {
        file: PathBuf,
    },
    /// Run as an MCP server (stdio by default; --http for streamable-HTTP style POST /mcp)
    Mcp {
        #[arg(long)] http: bool,
        /// HTTP port (loopback bind)
        #[arg(long, default_value_t = 7337)] port: u16,
        /// Optional bearer token (or $SELFHEAL_MCP_TOKEN / --token-file)
        #[arg(long)] token: Option<String>,
        /// Read bearer token from a file (trimmed)
        #[arg(long)] token_file: Option<PathBuf>,
        /// Origin headers allowlisted for HTTP MCP (repeatable; default: reject all Origin)
        #[arg(long)] allow_origin: Vec<String>,
    },
    /// Multi-harness support: install/list/detect selfheal into 50 agent harnesses
    #[command(subcommand)]
    Harness(HarnessCmd),
    /// One-shot: detect installed harnesses, install into all, report doctor status
    Setup {
        #[arg(long)] global: bool,
        #[arg(long)] dry_run: bool,
    },
    /// Harness hook adapter: read harness event JSON on stdin, surface healing state
    Hook { harness: String },
    /// Shell completions
    Completions {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(["bash", "zsh", "fish", "powershell"]))]
        shell: String,
    },
    /// Group failures by bug fingerprint (deduped bug list)
    #[command(subcommand)]
    Bugs(BugsCmd),
    /// Healing analytics report (JSON, or --html / --out report.html)
    Report {
        #[arg(long)] agent: Option<String>,
        #[arg(long)] html: bool,
        /// Write report to file (.html or .json by extension)
        #[arg(long)] out: Option<PathBuf>,
    },
    /// Watch a tools directory; edits auto re-register (NDJSON events)
    Watch {
        #[arg(long)] agent: String,
        dir: PathBuf,
        #[arg(long)] recursive: bool,
        #[arg(long, default_value_t = 500)] interval_ms: u64,
        /// Single scan then exit (CI/tests)
        #[arg(long)] once: bool,
    },
    /// Multi-agent handoff queue
    #[command(subcommand)]
    Handoff(HandoffCmd),
    /// Shared blackboard for multi-agent coordination
    #[command(subcommand)]
    Board(BoardCmd),
    /// Project workspace info/init
    #[command(subcommand)]
    Workspace(WorkspaceCmd),
}

#[derive(Subcommand, Debug)]
pub enum AgentCmd {
    Create {
        name: String,
        /// System prompt (default: built-in persona)
        #[arg(long, default_value = "You are a careful agent. Use tools, check results, admit failures.")] prompt: String,
        /// Prompt from file instead
        #[arg(long)] prompt_file: Option<PathBuf>,
        /// Optional model label (informational; the host harness owns the model)
        #[arg(long, default_value = "")] model: String,
        /// Comma-separated capabilities for orchestration routing (e.g. healing,planning)
        #[arg(long, default_value = "")] capabilities: String,
    },
    List,
    Get { who: String },
    Update {
        who: String,
        #[arg(long)] prompt: Option<String>,
        #[arg(long)] prompt_file: Option<PathBuf>,
        #[arg(long)] model: Option<String>,
        #[arg(long)] capabilities: Option<String>,
    },
    Delete { who: String },
}

#[derive(Subcommand, Debug)]
pub enum ToolCmd {
    /// Add a tool from --file / --code. Python tools must define `def <name>(...)`.
    Add {
        #[arg(long)] agent: String,
        #[arg(long)] name: String,
        #[arg(long, default_value = "")] desc: String,
        /// Source file, or - for stdin
        #[arg(long)] file: Option<String>,
        /// Inline source
        #[arg(long)] code: Option<String>,
        #[arg(long, default_value = "python")] runtime: String,
    },
    List {
        #[arg(long)] agent: String,
    },
    Get {
        /// Tool id, or name with --agent
        who: String,
        #[arg(long)] agent: Option<String>,
    },
    Import {
        #[arg(long)] agent: String,
        /// Directory of .py/.sh files
        dir: PathBuf,
        #[arg(long)] recursive: bool,
    },
    /// Execute a tool once without strike tracking side effects beyond logging (same as `run`)
    Test {
        #[arg(long)] agent: String,
        #[arg(long)] tool: String,
        #[arg(long, default_value = "{}")] args: String,
        #[arg(long, default_value_t = 10)] timeout: u64,
    },
    Delete { id: i64 },
    /// Patch history for a tool (or all tools)
    History {
        #[arg(long)] tool: Option<i64>,
        #[arg(long, default_value_t = 50)] limit: i64,
    },
}

#[derive(Subcommand, Debug)]
pub enum HealCmd {
    /// Structured error analysis for a failed log (or raw traceback+code files)
    Analyze {
        #[arg(long)] log: Option<i64>,
        #[arg(long)] traceback_file: Option<PathBuf>,
        #[arg(long)] code_file: Option<PathBuf>,
    },
    /// Build the surgical healer prompt (system+user) for the host agent from a failed log
    Prompt { #[arg(long)] log: i64 },
    /// Parse + validate a proposed patch; --apply stores it PENDING and updates the tool
    Propose {
        /// Triggering failed log id (fills error/thoughts; recommended)
        #[arg(long)] log: Option<i64>,
        /// Tool id or name (required unless --log resolves it)
        #[arg(long)] tool: Option<String>,
        /// Agent id/name (to resolve --tool by name)
        #[arg(long)] agent: Option<String>,
        /// File containing the healer response (fenced code ok), or - for stdin
        #[arg(long, default_value = "-")] patch_file: String,
        /// Actually apply the patch to the tool (creates PENDING patch)
        #[arg(long)] apply: bool,
        /// Force whole-file replacement instead of surgical function splice
        #[arg(long)] whole: bool,
        /// Required to apply patches to shell-runtime tools (CLI-only trust gate)
        #[arg(long)] trust_shell: bool,
    },
    /// Re-execute the original failing call; VERIFIED on success, REJECTED + auto-revert on failure
    Verify {
        #[arg(long)] patch: i64,
        /// Override args JSON (default: args of the triggering failed log)
        #[arg(long)] args: Option<String>,
        #[arg(long, default_value_t = 10)] timeout: u64,
        /// Also fuzz-gate: generated cases where old code passed but patched fails => REJECTED
        #[arg(long, default_value_t = 0)] fuzz: usize,
    },
    /// Revert a tool to a patch's old_code and mark the patch REJECTED
    Revert {
        #[arg(long)] patch: i64,
    },
    /// List deterministic auto-fix recipes
    Recipes,
    /// Generate a recipe-based fix for a failed log (validate; --apply to store PENDING patch)
    AutoFix {
        #[arg(long)] log: i64,
        #[arg(long)] apply: bool,
    },
    /// Shadow A/B: run old vs patched code over all recorded inputs for a tool
    Shadow {
        #[arg(long)] patch: Option<i64>,
        #[arg(long)] log: Option<i64>,
        #[arg(long)] tool: Option<String>,
        #[arg(long)] agent: Option<String>,
        /// Patch file (healer response) instead of a stored patch
        #[arg(long)] patch_file: Option<String>,
        #[arg(long, default_value_t = 10)] timeout: u64,
        #[arg(long, default_value_t = 50)] limit: i64,
    },
    /// Generate signature-derived test cases and run them against a tool (or a proposed patch)
    Fuzz {
        #[arg(long)] tool: String,
        #[arg(long)] agent: Option<String>,
        #[arg(long)] patch_file: Option<String>,
        #[arg(long, default_value_t = 24)] cases: usize,
        #[arg(long, default_value_t = 10)] timeout: u64,
    },
    /// Export a patch as git-ready artifacts (branch, diff, PR description); --commit to commit
    GitExport {
        #[arg(long)] patch: i64,
        /// Git repository directory
        #[arg(long)] repo: PathBuf,
        #[arg(long)] commit: bool,
    },
    /// List patches (optionally filtered)
    List {
        #[arg(long)] tool: Option<i64>,
        #[arg(long)] status: Option<String>,
        #[arg(long, default_value_t = 50)] limit: i64,
        #[arg(long, default_value_t = 0)] offset: i64,
    },
}

#[derive(Subcommand, Debug)]
pub enum LogCmd {
    List {
        #[arg(long)] agent: Option<String>,
        #[arg(long)] status: Option<String>,
        #[arg(long, default_value_t = 50)] limit: i64,
        #[arg(long, default_value_t = 0)] offset: i64,
    },
    Get { id: i64 },
    /// Recompute the hash chain over all logs; exit 1 if any link is broken
    Chain,
    /// Delete all but the newest N logs (breaks the chain; recorded in output)
    Prune {
        #[arg(long, default_value_t = 1000)] keep: i64,
    },
}

#[derive(Subcommand, Debug)]
pub enum BugsCmd {
    /// Deduped bug list grouped by fingerprint
    List {
        #[arg(long)] agent: Option<String>,
        #[arg(long, default_value_t = 50)] limit: i64,
    },
    /// All logs sharing a fingerprint (full or unique prefix)
    Get { fingerprint: String },
}

#[derive(Subcommand, Debug)]
pub enum HandoffCmd {
    /// Enqueue a handoff for another agent ('*' = any)
    Add {
        #[arg(long)] from: String,
        #[arg(long)] to: String,
        #[arg(long, default_value = "task")] kind: String,
        /// JSON payload, or @file, or - for stdin
        #[arg(long, default_value = "{}")] payload: String,
        #[arg(long)] log: Option<i64>,
    },
    List {
        #[arg(long)] agent: Option<String>,
        #[arg(long)] status: Option<String>,
        #[arg(long, default_value_t = 50)] limit: i64,
    },
    /// Atomically claim the oldest PENDING handoff for an agent
    Claim {
        agent: String,
        /// Only claim handoffs of this kind
        #[arg(long)] kind: Option<String>,
    },
    /// Mark a handoff DONE (or FAILED)
    Done {
        id: i64,
        #[arg(long, default_value = "DONE")] status: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum WorkspaceCmd {
    /// Show resolved workspace + db path + stats
    Show,
    /// Create workspace dir (.selfheal/) and initialise its db
    Init { dir: PathBuf },
}

#[derive(Subcommand, Debug)]
pub enum HarnessCmd {
    /// List all 50 registered harnesses with tier/category
    List,
    /// Which harnesses are present on this machine/project?
    Detect,
    /// Install skill+MCP+rules+commands+subagent into a harness (or all)
    Install {
        /// Harness id (see list); omit or "all" = every harness in the registry
        #[arg(long)] harness: Option<String>,
        /// Install to global (home) locations instead of project
        #[arg(long)] global: bool,
        #[arg(long)] dry_run: bool,
    },
    /// Remove a previous install (skill/MCP/rules/commands/subagent)
    Uninstall {
        #[arg(long)] harness: Option<String>,
        #[arg(long)] global: bool,
    },
    /// Per-harness installation status
    Doctor {
        #[arg(long)] harness: Option<String>,
        #[arg(long)] global: bool,
    },
    /// Emit the HTTP skill catalog index.json (OpenCode-style catalogs)
    Catalog {
        #[arg(long)] out: Option<std::path::PathBuf>,
    },
    /// Emit the support matrix as Markdown
    Matrix {
        #[arg(long)] out: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum BoardCmd {
    /// Post a note to the shared blackboard
    Post {
        #[arg(long)] author: String,
        #[arg(long, default_value = "general")] topic: String,
        #[arg(long)] body: String,
        #[arg(long)] log: Option<i64>,
    },
    /// List blackboard posts (newest first)
    List {
        #[arg(long)] topic: Option<String>,
        #[arg(long, default_value_t = 50)] limit: i64,
    },
}
