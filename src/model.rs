//! Core domain types. All types are serde-serialisable: agents (and the MCP
//! layer) consume exactly these shapes, so the JSON contracts *are* the API.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FAILURE_THRESHOLD: i64 = 3;
pub const MAX_TURNS: usize = 12;

/// Process exit codes — stable contract for host agents / shell scripts.
pub mod exit {
    pub const OK: i32 = 0;
    pub const DOMAIN_FAIL: i32 = 1; // tool failed, patch rejected, not found
    pub const VALIDATION_FAIL: i32 = 2;
    pub const HEALING_REQUIRED: i32 = 3;
    pub const CONFIG_FAIL: i32 = 4; // bad args, missing db, no python3
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Python,
    Shell,
    Builtin,
}
impl Runtime {
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "python" | "py" => Self::Python,
            "shell" | "sh" | "bash" => Self::Shell,
            "builtin" | "rust" => Self::Builtin,
            other => anyhow::bail!("unknown runtime '{other}' (python|shell|builtin)"),
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Shell => "shell",
            Self::Builtin => "builtin",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: i64,
    pub name: String,
    pub system_prompt: String,
    pub model_override: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub capabilities: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    pub id: i64,
    pub agent_id: i64,
    pub name: String,
    pub description: String,
    pub runtime: Runtime,
    pub code: String,
    pub original_code: String,
    pub is_active: bool,
    pub version: i64,
    pub healing_attempts: i64,
    pub code_hash: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Slim tool view (no source) for listings / LLM tool declarations.
#[derive(Debug, Clone, Serialize)]
pub struct ToolSummary {
    pub id: i64,
    pub agent_id: i64,
    pub name: String,
    pub description: String,
    pub runtime: Runtime,
    pub version: i64,
    pub healing_attempts: i64,
    pub code_hash: String,
    pub params: Vec<Param>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionLog {
    pub id: i64,
    pub agent_id: i64,
    pub tool_id: Option<i64>,
    pub tool_name: String,
    pub input: Value,
    pub output: Value,
    pub error: Option<String>,
    pub code_snapshot: String,
    pub thoughts: Option<String>,
    pub prompt: Option<String>,
    pub status: String, // SUCCESS | FAILED
    pub strikes: i64,
    pub duration_ms: f64,
    pub exit_code: i64,
    pub created_at: String,
    pub hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Patch {
    pub id: i64,
    pub tool_id: i64,
    pub tool_name: String,
    pub version_before: i64,
    pub old_code: String,
    pub new_code: String,
    pub healer_response: String,
    pub error_trigger: String,
    pub status: String, // PENDING | VERIFIED | REJECTED
    pub retry_log_id: Option<i64>,
    pub created_at: String,
    #[serde(default)]
    pub verified_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_log_id: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trigger_fp: String,
}

/// One step of a host-authored plan (`selfheal plan run`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStep {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thoughts: Option<String>,
    /// Optional step id for DAG plans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Step ids that must finish before this step (DAG plans run levels in parallel).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub agent: String,
    #[serde(default)]
    pub prompt: String,
    pub steps: Vec<PlanStep>,
}

/// NDJSON event emitted while running a plan / healing. Host UIs stream these.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub data: Value,
}
impl Event {
    pub fn new(kind: &str, data: Value) -> Self {
        Self { kind: kind.into(), data }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorAnalysis {
    pub error_type: String,
    pub error_message: String,
    pub line_number: Option<i64>,
    pub function_name: Option<String>,
    pub context_lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub check: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
