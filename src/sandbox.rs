//! Sandboxed tool execution. Python tools run in a subprocess with a
//! restricted-builtins driver, scrubbed environment, CPU/memory rlimits and
//! a hard wall-clock timeout (no Docker required). Shell tools get the same
//! limits; builtin tools execute in-process in Rust.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::model::Runtime;

pub const MAX_CODE_BYTES: usize = 64 * 1024;

pub fn python_bin() -> Option<String> {
    static CACHE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        if let Ok(p) = std::env::var("SELFHEAL_PYTHON") {
            let pb = Path::new(&p);
            if pb.is_absolute() && pb.exists() { return Some(p); }
            // relative/unusable SELFHEAL_PYTHON is ignored (never PATH-resolved blindly)
        }
        for cand in ["/usr/local/bin/python3", "/usr/bin/python3", "/bin/python3"] {
            if Path::new(cand).exists() { return Some(cand.to_string()); }
        }
        for cand in ["python3", "python"] {
            if Command::new(cand).arg("--version").stdout(Stdio::null()).stderr(Stdio::null())
                .status().map(|s| s.success()).unwrap_or(false) { return Some(cand.into()); }
        }
        None
    }).clone()
}

#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub ok: bool,
    pub output: Value,
    pub error: Option<String>,
    pub duration_ms: f64,
    pub exit_code: i64,
}

fn spawn_limited(mut cmd: Command, timeout_secs: u64) -> Result<Child> {
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        let cpu_secs = timeout_secs + 2;
        cmd.pre_exec(move || {
            #[repr(C)] struct RLim { cur: u64, max: u64 }
            extern "C" { fn setrlimit(resource: i32, lim: *const RLim) -> i32; fn setsid() -> i32; }
            let _ = setsid();
            let limits: [(i32, u64); 4] = [
                (0, cpu_secs),            // RLIMIT_CPU
                (1, 512 << 20),           // RLIMIT_AS
                // RLIMIT_CORE deliberately omitted: setting it kills interpreter
                // startup in the Rust-spawned child on this platform (bisected).
                // RLIMIT_NPROC deliberately omitted: it counts threads per real-uid
                // system-wide and breaks interpreter startup on shared machines.
                (7, 256),                 // RLIMIT_NOFILE
                (9, 64 << 20),            // RLIMIT_FSIZE
            ];
            for (res, val) in limits.iter() {
                let lim = RLim { cur: *val, max: *val };
                if setrlimit(*res, &lim) != 0 { return Err(std::io::Error::last_os_error()); }
            }
            Ok(())
        });
    }
    cmd.spawn().context("spawn failed")
}

fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
        let rc = unsafe { kill(-(child.id() as i32), 9) };
        if rc == 0 { return; }
    }
    let _ = child.kill();
}

pub const OUTPUT_CAP: usize = 1 << 20;

fn spawn_reader(mut r: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        let mut overflow = false;
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() < OUTPUT_CAP {
                        let take = (OUTPUT_CAP - buf.len()).min(n);
                        buf.extend_from_slice(&chunk[..take]);
                        if take < n { overflow = true; }
                    } else { overflow = true; }
                }
            }
        }
        (buf, overflow)
    })
}

/// Run a command, feed stdin, capture stdout/stderr (each capped at 1MiB —
/// excess is drained and discarded), enforce timeout by killing the process
/// group. Returns (stdout, stderr, exit_code, timed_out, overflow).
fn run_captured(mut cmd: Command, stdin_data: &[u8], timeout_secs: u64) -> (String, String, Option<i32>, bool, bool) {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match spawn_limited(cmd, timeout_secs) {
        Ok(c) => c,
        Err(e) => return (String::new(), format!("spawn error: {e}"), None, false, false),
    };
    #[cfg(windows)]
    let _job_guard = WinJobGuard::assign(&child);
    let out_rd = child.stdout.take().map(spawn_reader);
    let err_rd = child.stderr.take().map(spawn_reader);
    if let Some(mut si) = child.stdin.take() {
        let data = stdin_data.to_vec();
        std::thread::spawn(move || { let _ = si.write_all(&data); });
    }
    let timeout = Duration::from_secs(timeout_secs.max(1));
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    timed_out = true;
                    kill_group(&mut child);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    let code = child.wait().ok().and_then(|s| s.code());
    let (out_b, out_ov) = out_rd.and_then(|h| h.join().ok()).unwrap_or_default();
    let (err_b, err_ov) = err_rd.and_then(|h| h.join().ok()).unwrap_or_default();
    let mut so = String::from_utf8_lossy(&out_b).into_owned();
    let mut se = String::from_utf8_lossy(&err_b).into_owned();
    if out_ov { so.push_str("\n[output truncated at 1MiB cap]"); }
    if err_ov { se.push_str("\n[output truncated at 1MiB cap]"); }
    (so, se, code, timed_out, out_ov || err_ov)
}

const RUNNER_PY: &str = r##"
import builtins as _b
import json, sys, traceback
SAFE = {n: getattr(_b, n) for n in
        ["len","range","min","max","sum","abs","round","sorted","enumerate","str","int",
         "float","bool","list","dict","tuple","set","zip","map","filter","any","all",
         "isinstance","print","Exception","ValueError","TypeError","KeyError","RuntimeError"]
        if hasattr(_b, n)}
def _audit(event, args):
    if (event in ("open", "subprocess.Popen", "os.system", "pty.spawn", "import")
            or event.startswith(("os.exec", "os.spawn", "ctypes.", "socket.", "urllib.", "webbrowser."))):
        raise PermissionError("sandbox: blocked %s" % event)
func_name, path, result_path = sys.argv[1], sys.argv[2], sys.argv[3]
code = open(path, encoding="utf-8").read()
raw = sys.stdin.read()
result_fh = open(result_path, "w", encoding="utf-8")
sys.addaudithook(_audit)
try:
    args = json.loads(raw) if raw.strip() else {}
    ns = {"__builtins__": SAFE}
    exec(compile(code, "<tool:%s>" % func_name, "exec"), ns)
    fn = ns.get(func_name)
    if not callable(fn):
        print("tool code must define callable %s" % func_name, file=sys.stderr); sys.exit(127)
    result = fn(**args) if isinstance(args, dict) else fn(args)
    result_fh.write(json.dumps({"result": result}, default=str))
    result_fh.close()
except Exception:
    traceback.print_exc()
    sys.exit(1)
"##;

const BATCH_RUNNER_PY: &str = r##"
import builtins as _b
import json, signal, sys, traceback
SAFE = {n: getattr(_b, n) for n in
        ["len","range","min","max","sum","abs","round","sorted","enumerate","str","int",
         "float","bool","list","dict","tuple","set","zip","map","filter","any","all",
         "isinstance","print","Exception","ValueError","TypeError","KeyError","RuntimeError"]
        if hasattr(_b, n)}
def _audit(event, args):
    if (event in ("open", "subprocess.Popen", "os.system", "pty.spawn", "import")
            or event.startswith(("os.exec", "os.spawn", "ctypes.", "socket.", "urllib.", "webbrowser."))):
        raise PermissionError("sandbox: blocked %s" % event)
func_name, path, per_case, result_path = sys.argv[1], sys.argv[2], float(sys.argv[3]), sys.argv[4]
code = open(path, encoding="utf-8").read()
cases = json.loads(sys.stdin.read() or "[]")
result_fh = open(result_path, "w", encoding="utf-8")
sys.addaudithook(_audit)
def _handler(signum, frame):
    raise TimeoutError("case timed out")
signal.signal(signal.SIGALRM, _handler)
results = []
try:
    ns = {"__builtins__": SAFE}
    exec(compile(code, "<tool:%s>" % func_name, "exec"), ns)
    fn = ns.get(func_name)
    if not callable(fn):
        raise RuntimeError("tool code must define callable %s" % func_name)
except Exception:
    err = traceback.format_exc()
    results = [{"ok": False, "error": err} for _ in cases]
    result_fh.write(json.dumps({"results": results}, default=str)); result_fh.close(); sys.exit(0)
for args in cases:
    signal.setitimer(signal.ITIMER_REAL, per_case)
    try:
        result = fn(**args) if isinstance(args, dict) else fn(args)
        results.append({"ok": True, "result": result})
    except TimeoutError:
        results.append({"ok": False, "error": "case timed out"})
    except Exception:
        results.append({"ok": False, "error": traceback.format_exc()})
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
result_fh.write(json.dumps({"results": results}, default=str))
result_fh.close()
"##;

pub const VALIDATOR_PY: &str = r##"
import ast, json, sys
path, func_name = sys.argv[1], sys.argv[2]
code = open(path, encoding="utf-8").read()
out = {"checks": [], "params": [], "has_function": False, "syntax_ok": False}
try:
    tree = ast.parse(code, filename="<healer_patch>")
    out["syntax_ok"] = True
    out["checks"].append({"check": "syntax (ast.parse)", "passed": True})
except SyntaxError as e:
    out["checks"].append({"check": "syntax (ast.parse)", "passed": False, "error": str(e)})
    print(json.dumps(out)); sys.exit(0)
DENY_NAMES = {"exec","eval","compile","__import__","open","input","breakpoint","globals","locals",
              "vars","dir","getattr","setattr","delattr","hasattr","memoryview","help","exit","quit","super","type","object"}
bad = []
for node in ast.walk(tree):
    if isinstance(node, (ast.Import, ast.ImportFrom)):
        bad.append("import: " + ",".join(a.name for a in node.names))
    if isinstance(node, ast.ClassDef):
        bad.append("class definition not allowed: " + node.name)
    if isinstance(node, ast.Global):
        bad.append("global statement not allowed")
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.decorator_list:
        bad.append("decorators not allowed: " + node.name)
    if isinstance(node, ast.Attribute) and node.attr.startswith("_"):
        bad.append("private/dunder attribute access: ." + node.attr)
    if isinstance(node, ast.Name):
        if node.id in DENY_NAMES:
            bad.append("forbidden name: " + node.id)
        elif node.id.startswith("_"):
            bad.append("private name not allowed: " + node.id)
    if isinstance(node, ast.Call):
        fn = node.func
        name = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else "")
        if name in DENY_NAMES:
            bad.append("forbidden call: " + name)
        if name in ("format", "format_map"):
            bad.append("forbidden call: " + name + " (format-string attribute traversal)")
for node in tree.body:
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
        continue
    if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str):
        continue
    if isinstance(node, (ast.Assign, ast.AnnAssign)):
        val = node.value
        if val is not None and any(isinstance(n, ast.Call) for n in ast.walk(val)):
            bad.append("top-level assignment with call not allowed")
        continue
    bad.append("top-level statement not allowed: " + type(node).__name__)
out["checks"].append({"check": "dangerous patterns", "passed": not bad,
                      **({} if not bad else {"error": "; ".join(sorted(set(bad)))})})
for node in ast.walk(tree):
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == func_name:
        out["has_function"] = True
        a = node.args
        entries = []
        def ann_of(x):
            return ast.unparse(x.annotation) if x.annotation else None
        posargs = list(a.posonlyargs) + list(a.args)
        defaults = [None] * (len(posargs) - len(a.defaults)) + list(a.defaults)
        for x, d in zip(posargs, defaults):
            entries.append({"name": x.arg, "kind": "pos", "annotation": ann_of(x),
                            "required": d is None, "default": (ast.unparse(d) if d is not None else None)})
        if a.vararg:
            entries.append({"name": "*" + a.vararg.arg, "kind": "var", "annotation": ann_of(a.vararg), "required": False, "default": None})
        for x, d in zip(a.kwonlyargs, a.kw_defaults):
            entries.append({"name": x.arg, "kind": "kwonly", "annotation": ann_of(x),
                            "required": d is None, "default": (ast.unparse(d) if d is not None else None)})
        if a.kwarg:
            entries.append({"name": "**" + a.kwarg.arg, "kind": "kwarg", "annotation": ann_of(a.kwarg), "required": False, "default": None})
        out["params"] = entries
        break
out["checks"].append({"check": "defines expected function", "passed": out["has_function"],
                      **({} if out["has_function"] else {"error": "no def %s(...)" % func_name})})
print(json.dumps(out))
"##;

fn tmpdir(tag: &str) -> std::io::Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0);
    let rand_part = || -> String {
        let mut seed = [0u8; 8];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            use std::io::Read as _;
            let _ = f.read_exact(&mut seed);
            seed.iter().map(|b| format!("{b:02x}")).collect()
        } else {
            let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .map(|d| (d.as_nanos() & 0xffffffffffffffff) as u64).unwrap_or(0);
            format!("{:016x}", n ^ (std::process::id() as u64) << 32)
        }
    };
    for _ in 0..16 {
        let p = std::env::temp_dir().join(format!("selfheal-{tag}-{}-{}-{}",
            std::process::id(), rand_part(), CTR.fetch_add(1, Ordering::Relaxed)));
        match std::fs::create_dir(&p) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
                }
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not create unique temp dir"))
}

fn scrubbed_env(cmd: &mut Command, dir: &std::path::Path) {
    let python_dir = python_bin().and_then(|py| {
        std::path::Path::new(&py).parent().map(|p| p.display().to_string())
    }).unwrap_or_default();
    #[cfg(windows)]
    let path_val = format!("{python_dir};C:\\Windows\\System32;C:\\Windows");
    #[cfg(not(windows))]
    let path_val = format!("{python_dir}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin");
    cmd.env_clear()
        .env("PATH", path_val)
        .env("HOME", dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONNOUSERSITE", "1")
        .current_dir(dir);
    #[cfg(windows)]
    if let Ok(sr) = std::env::var("SYSTEMROOT") { cmd.env("SYSTEMROOT", sr); }
}

/// Opt-in strict sandbox (--sandbox strict / SELFHEAL_SANDBOX=strict):
/// Linux bwrap (no network, ro system dirs, private tmp bind) or macOS
/// sandbox-exec (deny network, writes only in the tool tmpdir). Fails
/// closed when the wrapper binary is unavailable.
pub fn sandbox_strict() -> bool {
    std::env::var("SELFHEAL_SANDBOX").map(|v| v == "strict").unwrap_or(false)
}

fn wrap_sandbox(cmd: Command, dir: &std::path::Path) -> Result<Command, String> {
    if !sandbox_strict() { return Ok(cmd); }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let envs: Vec<(String, String)> = cmd.get_envs()
        .filter_map(|(k, v)| v.map(|v| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())))
        .collect();
    #[cfg(target_os = "linux")]
    {
        let bwrap = ["/usr/bin/bwrap", "/bin/bwrap"].iter()
            .find(|p| std::path::Path::new(p).exists())
            .ok_or("strict sandbox unavailable: bwrap not found (install bubblewrap or use --sandbox basic)")?;
        let mut c = Command::new(bwrap);
        for d in ["/usr", "/bin", "/lib", "/lib64", "/etc"] {
            if std::path::Path::new(d).exists() { c.arg("--ro-bind").arg(d).arg(d); }
        }
        c.arg("--bind").arg(dir).arg(dir)
         .arg("--proc").arg("/proc").arg("--dev").arg("/dev").arg("--unshare-net")
         .arg("--clearenv");
        for (k, v) in &envs { c.arg("--setenv").arg(k).arg(v); }
        c.arg("--chdir").arg(dir).arg("--").arg(&program).args(&args);
        return Ok(c);
    }
    #[cfg(target_os = "macos")]
    {
        let exe = "/usr/bin/sandbox-exec";
        if !std::path::Path::new(exe).exists() {
            return Err("strict sandbox unavailable: sandbox-exec not found".into());
        }
        let dir_s = dir.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
        let profile = format!("(version 1)(allow default)(deny network*)(deny file-write*)(allow file-write* (subpath \"{dir_s}\"))");
        let mut c = Command::new(exe);
        c.arg("-p").arg(profile).arg("--").arg(&program).args(&args);
        // sandbox-exec inherits env; preserve scrubbed env + cwd of source cmd implicitly
        for (k, v) in &envs { c.env(k, v); }
        c.current_dir(dir);
        return Ok(c);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Err("strict sandbox not supported on this platform (use --sandbox basic)".to_string())
}

/// Shell command for a shell-runtime tool (sh on Unix, pwsh/cmd on Windows).
fn shell_command(code: &str) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("pwsh");
        c.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(code);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(code);
        c
    }
}

pub fn run_tool(runtime: Runtime, func_name: &str, code: &str, args: &Value, timeout_secs: u64) -> ExecOutcome {
    let start = Instant::now();
    let ms = || start.elapsed().as_secs_f64() * 1000.0;
    match runtime {
        Runtime::Builtin => {
            let (ok, out, err) = run_builtin(func_name, args);
            ExecOutcome { ok, output: out, error: err, duration_ms: ms(), exit_code: if ok { 0 } else { 1 } }
        }
        Runtime::Shell => {
            let mut cmd = shell_command(code);
            let dir = match tmpdir("sh") { Ok(d) => d, Err(e) =>
                return ExecOutcome { ok: false, output: Value::Null, error: Some(format!("tmpdir: {e}")),
                                     duration_ms: ms(), exit_code: 1 } };
            scrubbed_env(&mut cmd, &dir);
            let cmd = match wrap_sandbox(cmd, &dir) { Ok(c) => c, Err(e) =>
                return ExecOutcome { ok: false, output: Value::Null, error: Some(e), duration_ms: ms(), exit_code: 1 } };
            let (stdout, stderr, code_i, timed_out, overflow) = run_captured(cmd, args.to_string().as_bytes(), timeout_secs);
            let _ = std::fs::remove_dir_all(&dir);
            if overflow {
                return ExecOutcome { ok: false, output: Value::Null,
                    error: Some(format!("shell tool '{func_name}' exceeded the 1MiB output cap")),
                    duration_ms: ms(), exit_code: -1 };
            }
            if timed_out {
                return ExecOutcome { ok: false, output: Value::Null,
                    error: Some(format!("shell tool '{func_name}' timed out after {timeout_secs}s")),
                    duration_ms: ms(), exit_code: -1 };
            }
            let ok = code_i == Some(0);
            let output = serde_json::from_str::<Value>(stdout.trim()).unwrap_or_else(|_| json!(stdout.trim()));
            ExecOutcome { ok, output: if ok { output } else { Value::Null },
                error: if ok { None } else { Some(if stderr.trim().is_empty() { stdout } else { stderr }) },
                duration_ms: ms(), exit_code: code_i.unwrap_or(1) as i64 }
        }
        Runtime::Python => {
            let py = match python_bin() {
                Some(p) => p,
                None => return ExecOutcome { ok: false, output: Value::Null,
                    error: Some("python3 not found (set SELFHEAL_PYTHON)".into()),
                    duration_ms: ms(), exit_code: 127 },
            };
            let dir = match tmpdir("py") { Ok(d) => d, Err(e) =>
                return ExecOutcome { ok: false, output: Value::Null, error: Some(format!("tmpdir: {e}")),
                                     duration_ms: ms(), exit_code: 1 } };
            let tool_path = dir.join("tool.py");
            let driver_path = dir.join("driver.py");
            let result_path = dir.join("result.json");
            if std::fs::write(&tool_path, code).is_err() || std::fs::write(&driver_path, RUNNER_PY).is_err() {
                return ExecOutcome { ok: false, output: Value::Null, error: Some("write sandbox files failed".into()),
                                     duration_ms: ms(), exit_code: 1 };
            }
            let mut cmd = Command::new(&py);
            cmd.arg("-I").arg(&driver_path).arg(func_name).arg(&tool_path).arg(&result_path);
            scrubbed_env(&mut cmd, &dir);
            let cmd = match wrap_sandbox(cmd, &dir) { Ok(c) => c, Err(e) =>
                return ExecOutcome { ok: false, output: Value::Null, error: Some(e), duration_ms: ms(), exit_code: 1 } };
            let (stdout, stderr, code_i, timed_out, overflow) = run_captured(cmd, args.to_string().as_bytes(), timeout_secs);
            let result_file = std::fs::read_to_string(&result_path).ok();
            let _ = std::fs::remove_dir_all(&dir);
            if overflow {
                return ExecOutcome { ok: false, output: Value::Null,
                    error: Some(format!("python tool '{func_name}' exceeded the 1MiB output cap")),
                    duration_ms: ms(), exit_code: -1 };
            }
            if timed_out {
                return ExecOutcome { ok: false, output: Value::Null,
                    error: Some(format!("python tool '{func_name}' timed out after {timeout_secs}s")),
                    duration_ms: ms(), exit_code: -1 };
            }
            if code_i == Some(0) {
                // Result channel is a private file (tool print() goes to stdout
                // and cannot corrupt the result); fall back to stdout parsing.
                let parsed: Value = result_file.as_deref()
                    .and_then(|s| serde_json::from_str(s.trim()).ok())
                    .unwrap_or_else(|| serde_json::from_str(stdout.trim()).unwrap_or(Value::Null));
                ExecOutcome { ok: true, output: parsed.get("result").cloned().unwrap_or(parsed),
                              error: None, duration_ms: ms(), exit_code: 0 }
            } else {
                ExecOutcome { ok: false, output: Value::Null,
                    error: Some(if stderr.trim().is_empty() { format!("exit {code_i:?}: {stdout}") } else { stderr }),
                    duration_ms: ms(), exit_code: code_i.unwrap_or(1) as i64 }
            }
        }
    }
}

fn run_builtin(name: &str, args: &Value) -> (bool, Value, Option<String>) {
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match name {
        "echo" => (true, args.clone(), None),
        "upper" => (true, json!(s("text").to_uppercase()), None),
        "lower" => (true, json!(s("text").to_lowercase()), None),
        "word_count" => (true, json!({"count": s("text").split_whitespace().count()}), None),
        "sha256" => (true, json!({"sha256": crate::store::sha256_hex(&s("text"))}), None),
        "slugify" => {
            let slug: String = s("text").to_lowercase().chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
            let slug: String = slug.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
            (true, json!({"slug": slug}), None)
        }
        other => (false, Value::Null, Some(format!("unknown builtin tool '{other}' (echo|upper|lower|word_count|sha256|slugify)"))),
    }
}

/// Validate Python source via the embedded AST validator (accurate, matches
/// the original healer's ast.parse + dangerous-pattern gates). For non-Python
/// runtimes: size + non-empty checks only.
pub fn validate_python(code: &str, func_name: &str) -> (Vec<crate::model::CheckResult>, Vec<crate::model::Param>) {
    use crate::model::{CheckResult, Param};
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (Vec<CheckResult>, Vec<Param>)>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let key = format!("{func_name}:{}", crate::store::sha256_hex(code));
    if let Ok(m) = cache.lock() {
        if let Some(hit) = m.get(&key) { return hit.clone(); }
    }
    if code.len() > MAX_CODE_BYTES {
        return (vec![CheckResult { check: "size limit".into(), passed: false,
            error: Some(format!("{} bytes > {MAX_CODE_BYTES}", code.len())) }], vec![]);
    }
    let py = match python_bin() {
        Some(p) => p,
        None => return (vec![CheckResult { check: "python3 available".into(), passed: false,
            error: Some("python3 not found; cannot AST-validate (set SELFHEAL_PYTHON)".into()) }], vec![]),
    };
    let dir = match tmpdir("val") { Ok(d) => d, Err(e) =>
        return (vec![CheckResult { check: "tmpdir".into(), passed: false, error: Some(e.to_string()) }], vec![]) };
    let tool_path = dir.join("tool.py");
    let val_path = dir.join("validator.py");
    let _ = std::fs::write(&tool_path, code);
    let _ = std::fs::write(&val_path, VALIDATOR_PY);
    let mut cmd = Command::new(&py);
    cmd.arg("-I").arg(&val_path).arg(&tool_path).arg(func_name);
    scrubbed_env(&mut cmd, &dir);
    let (stdout, stderr, _, _, _) = run_captured(cmd, b"", 10);
    let _ = std::fs::remove_dir_all(&dir);
    let result = match serde_json::from_str::<Value>(&stdout) {
        Ok(v) => {
            let checks = v.get("checks").and_then(|c| c.as_array()).map(|arr| arr.iter().map(|c| CheckResult {
                check: c.get("check").and_then(|x| x.as_str()).unwrap_or("?").into(),
                passed: c.get("passed").and_then(|x| x.as_bool()).unwrap_or(false),
                error: c.get("error").and_then(|x| x.as_str()).map(|s| s.to_string()),
            }).collect()).unwrap_or_default();
            let params = v.get("params").and_then(|p| p.as_array()).map(|arr| arr.iter().map(|p| Param {
                name: p.get("name").and_then(|x| x.as_str()).unwrap_or("").into(),
                required: p.get("required").and_then(|x| x.as_bool()).unwrap_or(false),
                annotation: p.get("annotation").and_then(|x| x.as_str()).map(|s| s.to_string()),
                kind: p.get("kind").and_then(|x| x.as_str()).unwrap_or("pos").to_string(),
                default: p.get("default").and_then(|x| x.as_str()).map(|s| s.to_string()),
            }).collect()).unwrap_or_default();
            (checks, params)
        }
        Err(_) => (vec![CheckResult { check: "validator".into(), passed: false,
            error: Some(format!("validator failed: {stderr}")) }], vec![]),
    };
    if let Ok(mut m) = cache.lock() { m.insert(key, result.clone()); }
    result
}

pub struct CaseOutcome {
    pub ok: bool,
    pub detail: serde_json::Value,
}

/// Batch-run many cases against one Python tool version in a single
/// subprocess (tool code exec'd once; per-case SIGALRM timeout inside).
/// Returns None when the batch itself could not run (caller falls back).
pub fn run_python_cases(func_name: &str, code: &str, cases: &[serde_json::Value],
                        per_case_timeout: u64) -> Option<Vec<CaseOutcome>> {
    let py = python_bin()?;
    let dir = tmpdir("batch").ok()?;
    let tool_path = dir.join("tool.py");
    let driver_path = dir.join("driver.py");
    std::fs::write(&tool_path, code).ok()?;
    std::fs::write(&driver_path, BATCH_RUNNER_PY).ok()?;
    let result_path = dir.join("result.json");
    let mut cmd = Command::new(&py);
    cmd.arg("-I").arg(&driver_path).arg(func_name).arg(&tool_path)
       .arg(per_case_timeout.to_string()).arg(&result_path);
    scrubbed_env(&mut cmd, &dir);
    let cmd = wrap_sandbox(cmd, &dir).ok()?;
    let overall = (per_case_timeout.saturating_mul(cases.len() as u64) + 10).min(900);
    let (stdout, _stderr, code_i, timed_out, _ov) =
        run_captured(cmd, serde_json::to_string(cases).ok()?.as_bytes(), overall);
    let result_file = std::fs::read_to_string(&result_path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if timed_out || code_i != Some(0) { return None; }
    let parsed: serde_json::Value = result_file.as_deref()
        .and_then(|s| serde_json::from_str(s.trim()).ok())
        .or_else(|| serde_json::from_str(stdout.trim()).ok())?;
    let arr = parsed.get("results")?.as_array()?;
    Some(arr.iter().map(|r| CaseOutcome {
        ok: r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
        detail: if r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            r.get("result").cloned().unwrap_or(serde_json::Value::Null)
        } else {
            r.get("error").cloned().unwrap_or(serde_json::Value::Null)
        },
    }).collect())
}

/// Windows: assign child to a kill-on-close Job Object so the whole process
/// tree dies with us (dropped at end of run_captured). Best-effort: group
/// kill on timeout remains the fallback.
#[cfg(windows)]
struct WinJobGuard(isize);
#[cfg(windows)]
impl WinJobGuard {
    fn assign(child: &Child) -> Option<WinJobGuard> {
        use std::os::windows::io::AsRawHandle;
        extern "system" {
            fn CreateJobObjectW(attrs: *const u8, name: *const u16) -> isize;
            fn SetInformationJobObject(job: isize, class: i32, info: *const u8, len: u32) -> i32;
            fn AssignProcessToJobObject(job: isize, proc: isize) -> i32;
            fn CloseHandle(h: isize) -> i32;
        }
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job == 0 { return None; }
            // JOBOBJECT_EXTENDED_LIMIT_INFORMATION (112 bytes on x64):
            // LimitFlags at offset 16 = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE (0x2000).
            let mut buf = vec![0u8; 112];
            buf[16] = 0x20; buf[17] = 0x00; buf[18] = 0x00; buf[19] = 0x00;
            if SetInformationJobObject(job, 9, buf.as_ptr(), buf.len() as u32) == 0 {
                CloseHandle(job); return None;
            }
            if AssignProcessToJobObject(job, child.as_raw_handle() as isize) == 0 {
                CloseHandle(job); return None;
            }
            Some(WinJobGuard(job))
        }
    }
}
#[cfg(windows)]
impl Drop for WinJobGuard {
    fn drop(&mut self) {
        extern "system" { fn CloseHandle(h: isize) -> i32; }
        unsafe { CloseHandle(self.0); }
    }
}
