//! Healing engine — deterministic half of the original healer, minus the LLM.
//! The host agent supplies the intelligence (it reads `build_healer_prompt`
//! output and returns patched code); this module does everything mechanical:
//! traceback analysis, failing-function extraction, fenced-code parsing with
//! prose rejection, AST/safety validation, signature preservation, unified
//! diffs, surgical function replacement, and patch application via the store.
use crate::model::{CheckResult, ErrorAnalysis, Param, Runtime};
use crate::sandbox;

pub const HEALER_SYSTEM_PROMPT: &str = "\
You are an expert Python code surgeon. Your job is to fix exactly ONE bug\n\
in a tool function.\n\n\
Rules:\n\
- Output the COMPLETE corrected function inside a ```python ``` block.\n\
- Change ONLY the lines needed to fix the root cause.\n\
- Do NOT change the function signature, docstring, or unrelated code.\n\
- Do NOT use exec, eval, compile, __import__, open, or subprocess.\n\
- Imports are NOT allowed in tool code.\n";

/// Tool names become Python identifiers, filenames and git branch parts.
pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64
        && name.chars().enumerate().all(|(i, c)| c == '_' || c.is_ascii_alphabetic()
            || (i > 0 && c.is_ascii_digit()))
}

/// Parse a Python traceback into structured error info (port of the original
/// `analyze_error`): type/message from the final line, `<tool:name>` frame
/// line numbers, and ±3 lines of source context with a `>>>` marker.
pub fn analyze_error(traceback: &str, tool_code: &str) -> ErrorAnalysis {
    let mut out = ErrorAnalysis {
        error_type: "Unknown".into(),
        error_message: traceback.chars().take(500).collect(),
        line_number: None,
        function_name: None,
        context_lines: vec![],
    };
    for line in traceback.trim().lines().rev() {
        let l = line.trim();
        if l.contains(':') && !l.starts_with("Traceback") && !l.starts_with("File ") {
            if let Some((t, m)) = l.split_once(':') {
                out.error_type = t.trim().into();
                out.error_message = m.trim().into();
                break;
            }
        }
    }
    // Frames look like: File "<tool:mytool>", line 12, in mytool
    let mut rest = traceback;
    while let Some(pos) = rest.find("<tool:") {
        let after = &rest[pos + 6..];
        let fname_end = after.find('>').unwrap_or(after.len());
        let fname = &after[..fname_end];
        if let Some(lp) = after.find(", line ") {
            let num_str: String = after[lp + 7..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = num_str.parse::<i64>() {
                out.line_number = Some(n);
                // Prefer the actual failing function ("... , in helper") over the
                // file's <tool:name> — helpers fail inside multi-function tools.
                let frame_tail = &after[lp..];
                let in_fn = frame_tail.find(", in ").map(|p| frame_tail[p + 5..].trim()
                    .chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>())
                    .filter(|s| !s.is_empty());
                out.function_name = Some(in_fn.unwrap_or_else(|| fname.to_string()));
            }
        }
        rest = &after[fname_end..];
    }
    if let Some(lineno) = out.line_number {
        if !tool_code.is_empty() && lineno >= 1 {
            let lines: Vec<&str> = tool_code.lines().collect();
            let start = ((lineno - 4).max(0) as usize).min(lines.len());
            let end = ((lineno + 3) as usize).min(lines.len());
            for i in start..end {
                let marker = if (i as i64) == lineno - 1 { ">>>" } else { "   " };
                out.context_lines.push(format!("{marker} {}: {}", i + 1, lines[i]));
            }
        }
    }
    out
}

fn indent_of(line: &str) -> usize {
    let mut n = 0;
    for c in line.chars() {
        match c { ' ' => n += 1, '\t' => n += 4, _ => break }
    }
    n
}

/// (start_line_0idx, end_line_exclusive) of `def name(` in source, by dedent scan.
pub fn function_range(code: &str, function_name: &str) -> Option<(usize, usize)> {
    let lines: Vec<&str> = code.lines().collect();
    // Per-line: (bracket delta outside strings/comments, line starts inside a triple-quoted string)
    let mut infos: Vec<(i32, bool)> = Vec::with_capacity(lines.len());
    let mut tri: Option<char> = None;
    for line in &lines {
        let starts_in_triple = tri.is_some();
        let cs: Vec<char> = line.chars().collect();
        let mut delta = 0i32;
        let mut i = 0;
        while i < cs.len() {
            if let Some(q) = tri {
                if cs[i] == '\\' { i += 2; continue; }
                if cs[i] == q && i + 2 < cs.len() && cs[i + 1] == q && cs[i + 2] == q { tri = None; i += 3; continue; }
                i += 1; continue;
            }
            match cs[i] {
                '#' => break,
                '\'' | '"' => {
                    let q = cs[i];
                    if i + 2 < cs.len() && cs[i + 1] == q && cs[i + 2] == q {
                        // triple-quoted: find close on this line or enter triple state
                        let mut j = i + 3;
                        let mut closed = false;
                        while j < cs.len() {
                            if cs[j] == '\\' { j += 2; continue; }
                            if cs[j] == q && j + 2 < cs.len() && cs[j + 1] == q && cs[j + 2] == q { closed = true; j += 3; break; }
                            j += 1;
                        }
                        if !closed { tri = Some(q); }
                        i = j;
                    } else {
                        let mut j = i + 1;
                        while j < cs.len() {
                            if cs[j] == '\\' { j += 2; continue; }
                            if cs[j] == q { j += 1; break; }
                            j += 1;
                        }
                        i = j;
                    }
                }
                '(' | '[' | '{' => { delta += 1; i += 1; }
                ')' | ']' | '}' => { delta -= 1; i += 1; }
                _ => i += 1,
            }
        }
        infos.push((delta, starts_in_triple));
    }
    let needles = [format!("def {function_name}("), format!("async def {function_name}(")];
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if needles.iter().any(|n| t.starts_with(n)) {
            let ind = indent_of(line);
            let mut end = lines.len();
            let mut bracket = 0i32;
            for j in (i + 1)..lines.len() {
                bracket += infos[j].0;
                if bracket < 0 { bracket = 0; }
                let l = lines[j];
                if infos[j].1 || l.trim().starts_with('#') { continue; }
                if !l.trim().is_empty() && bracket == 0 && indent_of(l) <= ind {
                    end = j;
                    break;
                }
            }
            return Some((i, end));
        }
    }
    None
}

/// Source of one function, line-numbered (matches the original's display).
pub fn extract_failing_function(tool_code: &str, function_name: &str) -> Option<String> {
    let (s, e) = function_range(tool_code, function_name)?;
    let lines: Vec<&str> = tool_code.lines().collect();
    Some((s..e).map(|i| format!("{}: {}", i + 1, lines[i])).collect::<Vec<_>>().join("\n"))
}

/// Naive (no subprocess) parameter extraction from a `def` header — used for
/// cheap tool listings. Authoritative params come from AST validation.
pub fn naive_params(code: &str, function_name: &str) -> Vec<Param> {
    let (s, _) = match function_range(code, function_name) { Some(r) => r, None => return vec![] };
    let lines: Vec<&str> = code.lines().collect();
    let mut header = String::new();
    for l in &lines[s..] {
        header.push_str(l.trim());
        if l.contains("):") || l.contains(") ->") { break; }
        if header.len() > 512 { break; }
    }
    let open = match header.find('(') { Some(i) => i, None => return vec![] };
    let close = match header.rfind(')') { Some(i) => i, None => return vec![] };
    if close <= open { return vec![]; }
    header[open + 1..close].split(',')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() { return None; }
            let (name, ann, has_default) = match p.split_once('=') {
                Some((lhs, _)) => (lhs.trim(), lhs.split_once(':').map(|(_, a)| a.trim().to_string()), true),
                None => (p, p.split_once(':').map(|(_, a)| a.trim().to_string()), false),
            };
            let (name, ann2) = match name.split_once(':') {
                Some((n, a)) => (n.trim(), ann.or(Some(a.trim().into()))),
                None => (name, ann),
            };
            Some(Param { name: name.to_string(), required: !has_default && !name.starts_with('*'), annotation: ann2,
                         kind: if name.starts_with("**") { "kwarg".into() } else if name.starts_with('*') { "var".into() } else { "pos".into() },
                         default: if has_default { Some(String::new()) } else { None } })
        }).collect()
}

/// Replace one function in `original` with `new_fn_code` (surgical splice).
pub fn replace_function_in_code(original: &str, function_name: &str, new_fn_code: &str) -> Option<String> {
    let (s, e) = function_range(original, function_name)?;
    let (ps, pe) = function_range(new_fn_code, function_name)?;
    let orig_lines: Vec<&str> = original.lines().collect();
    let patch_lines: Vec<&str> = new_fn_code.lines().collect();
    let orig_indent = indent_of(orig_lines[s]);
    let patch_indent = indent_of(patch_lines[ps]);
    let dedent = |line: &str| -> String {
        let mut n = 0;
        for c in line.chars() {
            if n >= patch_indent { break; }
            match c { ' ' => n += 1, '\t' => n += 4, _ => break }
        }
        // strip up to patch_indent columns of leading whitespace
        let mut stripped = 0usize;
        let mut out = String::new();
        for c in line.chars() {
            if stripped < patch_indent && (c == ' ' || c == '\t') {
                stripped += if c == '\t' { 4 } else { 1 };
            } else { out.push(c); }
        }
        let _ = n;
        out
    };
    let mut out: Vec<String> = orig_lines[..s].iter().map(|l| l.to_string()).collect();
    for line in &patch_lines[ps..pe] {
        let d = dedent(line);
        if d.trim().is_empty() { out.push(String::new()); }
        else { out.push(format!("{}{d}", " ".repeat(orig_indent))); }
    }
    out.extend(orig_lines[e..].iter().map(|l| l.to_string()));
    let mut joined = out.join("\n");
    if original.ends_with('\n') { joined.push('\n'); }
    Some(joined)
}

/// Extract patched code from a healer response. Port of `parse_patched_code`:
/// fenced blocks win; unfenced prose ("Here is the fix…") is rejected so an
/// analysis paragraph can never be applied as code. Returns (code, format).
pub fn parse_patched_code(llm_response: &str, _tool_name: &str) -> (String, &'static str) {
    for pat in ["```python", "```"] {
        if let Some(start) = llm_response.find(pat) {
            let rest = &llm_response[start + pat.len()..];
            let after_nl = rest.strip_prefix(|c| c == '\n' || c == '\r').unwrap_or(rest);
            if let Some(end) = after_nl.find("```") {
                let code = after_nl[..end].trim();
                if !code.is_empty() { return (code.to_string(), "python"); }
            }
        }
    }
    let stripped = llm_response.trim();
    if stripped.is_empty() { return (String::new(), ""); }
    const PROSE: &[&str] = &["an analysis", "here is", "the issue", "i've", "i have", "the code",
        "the function", "this is", "let me", "to fix", "the problem", "the error", "after", "as an", "in order"];
    if !llm_response.contains("```") {
        let lower = stripped.chars().take(80).collect::<String>().to_lowercase();
        if PROSE.iter().any(|p| lower.starts_with(p)) { return (String::new(), ""); }
    }
    // Unfenced input: prose prefixes were rejected above; downstream
    // validation (defines-function / shell-shape) gates the rest.
    (stripped.to_string(), "raw")
}

pub fn unified_diff(old: &str, new: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff().context_radius(3)
        .header("old_code", "new_code")
        .to_string()
}

pub fn diff_stats(old: &str, new: &str) -> (usize, usize) {
    let d = similar::TextDiff::from_lines(old, new);
    let mut add = 0; let mut del = 0;
    for op in d.ops() {
        for change in d.iter_changes(&op) {
            match change.tag() {
                similar::ChangeTag::Insert => add += 1,
                similar::ChangeTag::Delete => del += 1,
                similar::ChangeTag::Equal => {}
            }
        }
    }
    (add, del)
}

fn is_prose_response(text: &str) -> bool {
    let first = text.trim().lines().next().unwrap_or("").to_lowercase();
    const PROSE: &[&str] = &["an analysis", "here is", "the issue", "i've", "i have", "the code",
        "this is", "let me", "to fix", "the problem", "the error", "after", "in order"];
    PROSE.iter().any(|p| first.starts_with(p))
}

/// Full validation pipeline. Python: AST syntax + dangerous patterns +
/// expected-function (via embedded validator subprocess) + signature
/// preservation vs the original's params. Shell/builtin: size + shape.
pub fn validate_patch(code: &str, runtime: Runtime, func_name: &str, original_code: Option<&str>)
    -> (Vec<CheckResult>, Vec<Param>)
{
    match runtime {
        Runtime::Python => {
            let (mut checks, params) = sandbox::validate_python(code, func_name);
            if let Some(orig) = original_code {
                if function_range(orig, func_name).is_some() {
                    // Signature preservation: same param names, same order.
                    let (_, orig_params_v) = sandbox::validate_python(orig, func_name);
                    let orig_owned: Vec<Param> = if orig_params_v.is_empty() {
                        naive_params(orig, func_name)
                    } else { orig_params_v };
                    let sig = |ps: &[Param]| -> Vec<String> { ps.iter().map(|p| format!("{}|{}|{}|{}|{}",
                        p.name, p.kind, p.annotation.clone().unwrap_or_default(),
                        p.default.is_some(), p.default.clone().unwrap_or_default())).collect() };
                    let (orig_sig, new_sig) = (sig(&orig_owned), sig(&params));
                    let same = orig_sig == new_sig;
                    checks.push(CheckResult {
                        check: "signature preserved".into(), passed: same,
                        error: if same { None } else { Some(format!("signature changed: {orig_sig:?} -> {new_sig:?}")) },
                    });
                } else {
                    // Multi-function original without a standalone `def name`
                    // at top level: surgical splice will target it; skip gate.
                }
            }
            (checks, params)
        }
        Runtime::Shell => (vec![
            CheckResult { check: "non-empty".into(), passed: !code.trim().is_empty(), error: None },
            CheckResult { check: "shell shape (not prose)".into(),
                passed: !is_prose_response(code),
                error: if is_prose_response(code) { Some("patch looks like prose, not a shell script".into()) } else { None } },
            CheckResult { check: "size limit".into(), passed: code.len() <= sandbox::MAX_CODE_BYTES,
                error: if code.len() <= sandbox::MAX_CODE_BYTES { None } else { Some(format!("{} bytes", code.len())) } },
        ], vec![]),
        Runtime::Builtin => (vec![CheckResult {
            check: "known builtin".into(),
            passed: ["echo", "upper", "lower", "word_count", "sha256", "slugify"].contains(&func_name),
            error: None,
        }], vec![]),
    }
}

pub fn all_passed(checks: &[CheckResult]) -> bool {
    !checks.is_empty() && checks.iter().all(|c| c.passed)
}

/// Build the (system, user) healer prompt for the host agent — same surgical
/// template as the original, plus retrieved patch-memory context.
pub fn build_healer_prompt(tool_name: &str, runtime: Runtime, analysis: &ErrorAnalysis,
                           tool_code: &str, thoughts: &str, rag_context: &str) -> (String, String) {
    let lang = match runtime { Runtime::Python => "python", Runtime::Shell => "sh", Runtime::Builtin => "text" };
    let system = match runtime {
        Runtime::Python => HEALER_SYSTEM_PROMPT.to_string(),
        _ => format!("You maintain a {runtime:?} tool named '{tool_name}'. Output the COMPLETE corrected tool in a ```{lang} block. Change only what fixes the root cause."),
    };
    let numbered = extract_failing_function(tool_code, tool_name).unwrap_or_else(|| tool_code.to_string());
    let ctx = analysis.context_lines.join("\n");
    let user = format!(
"── ERROR ANALYSIS ──\nType: {}\nMessage: {}\nLine: {} in function `{}`\n\n\
── FAILING FUNCTION (with line numbers) ──\n```\n{}\n```\n\n\
── ERROR CONTEXT ──\n```\n{}\n```\n\n\
── AGENT REASONING BEFORE CALL ──\n{}\n\n\
── SIMILAR PAST FIXES (patch memory) ──\n{}\n\n\
── INSTRUCTION ──\nOutput the COMPLETE corrected function inside a ```{lang} ``` block.\n\
Fix the root cause of the error on line {}.",
        analysis.error_type, analysis.error_message,
        analysis.line_number.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
        analysis.function_name.clone().unwrap_or_else(|| tool_name.into()),
        numbered, ctx, thoughts, rag_context,
        analysis.line_number.map(|n| n.to_string()).unwrap_or_else(|| "?".into()));
    (system, user)
}

pub fn build_rag_context(entries: &[serde_json::Value]) -> String {
    if entries.is_empty() { return "No similar past fixes found.".into(); }
    let mut s = String::from("The following are similar past failures/successes from patch memory:");
    for (i, e) in entries.iter().enumerate() {
        let content = e.get("content").and_then(|v| v.as_str()).unwrap_or("");
        s.push_str(&format!("\n\n--- Memory {} ({}) ---\n{}", i + 1,
            e.get("kind").and_then(|v| v.as_str()).unwrap_or("?"),
            content.chars().take(400).collect::<String>()));
    }
    s
}

// ── Failure fingerprinting ────────────────────────────────────────────

/// Normalise an error message for fingerprinting: digits, quoted strings,
/// hex ids and paths collapse to placeholders so the *same bug* hashes alike
/// across different inputs/line numbers.
pub fn normalize_error_msg(msg: &str) -> String {
    let cs: Vec<char> = msg.chars().collect();
    let mut out = String::with_capacity(msg.len());
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            '\'' | '"' => {
                // Apostrophes inside words (don't, can't) are not quote opens.
                let prev_alnum = i > 0 && cs[i - 1].is_alphanumeric();
                let next_alnum = i + 1 < cs.len() && cs[i + 1].is_alphanumeric();
                if prev_alnum && next_alnum { out.push(c); i += 1; continue; }
                // Find a closing quote on the same line; unmatched quotes stay literal.
                let mut j = i + 1;
                let mut found = None;
                while j < cs.len() {
                    if cs[j] == '\n' { break; }
                    if cs[j] == c { found = Some(j); break; }
                    j += 1;
                }
                match found {
                    Some(j) => {
                        // Keep quoted tokens distinct (KeyError keys matter) via short hash.
                        let inner: String = cs[i + 1..j].iter().collect();
                        let h = crate::store::sha256_hex(&inner);
                        out.push_str(&format!("'<q:{}>'", &h[..8]));
                        i = j + 1;
                    }
                    None => { out.push(c); i += 1; }
                }
            }
            c if c.is_ascii_digit() => {
                out.push_str("<n>");
                i += 1;
                while i < cs.len() && (cs[i].is_ascii_digit() || cs[i] == '.' || cs[i] == 'x' || cs[i].is_ascii_hexdigit()) { i += 1; }
                if i < cs.len() { out.push(cs[i]); i += 1; }
            }
            '/' => {
                out.push_str("<path>");
                i += 1;
                while i < cs.len() {
                    let c2 = cs[i]; i += 1;
                    if c2.is_whitespace() { out.push(c2); break; }
                }
            }
            _ => { out.push(c); i += 1; }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn fingerprint(tool_name: &str, error_text: &str, tool_code: &str) -> String {
    let a = analyze_error(error_text, tool_code);
    let offending = a.line_number
        .and_then(|n| tool_code.lines().nth((n - 1).max(0) as usize))
        .unwrap_or("")
        .trim()
        .to_string();
    let no_frame = if a.line_number.is_none() {
        error_text.chars().take(300).collect::<String>()
    } else { String::new() };
    let material = format!("{}|{}|{}|{}|{}", tool_name, a.error_type,
                           normalize_error_msg(&a.error_message), offending.split_whitespace().collect::<Vec<_>>().join(" "),
                           normalize_error_msg(&no_frame));
    crate::store::sha256_hex(&material)
}

// ── Auto-fix recipe library ───────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct RecipeHit {
    pub recipe: String,
    pub explanation: String,
    pub new_code: String,
}

fn default_for(ann: Option<&str>) -> Option<&'static str> {
    match ann.map(|a| a.trim()) {
        Some("str") => Some("\"\""),
        Some("int") => Some("0"),
        Some("float") => Some("0.0"),
        Some("bool") => Some("False"),
        Some("list") => Some("[]"),
        Some("dict") => Some("{}"),
        _ => None,
    }
}
fn return_annotation(code: &str, func: &str) -> Option<String> {
    let (s, _) = function_range(code, func)?;
    let mut header = code.lines().skip(s).take(3).collect::<Vec<_>>().join("\n");
    if let Some(pos) = header.find("->") {
        let rest = &header[pos + 2..];
        let ann: String = rest.chars().take_while(|c| *c != ':' && *c != '(').collect();
        return Some(ann.trim().to_string());
    }
    header.clear();
    None
}
fn failing_line_idx(code: &str, a: &ErrorAnalysis) -> Option<usize> {
    a.line_number.and_then(|n| if n >= 1 && (n as usize) <= code.lines().count() { Some((n - 1) as usize) } else { None })
}
fn replace_line(code: &str, idx: usize, new_line: &str) -> String {
    let mut lines: Vec<String> = code.lines().map(|l| l.to_string()).collect();
    if idx < lines.len() { lines[idx] = new_line.to_string(); }
    let mut s = lines.join("\n");
    if code.ends_with('\n') { s.push('\n'); }
    s
}
fn insert_after_def(code: &str, func: &str, guard_lines: &[String]) -> Option<String> {
    let (s, _) = function_range(code, func)?;
    let mut lines: Vec<String> = code.lines().map(|l| l.to_string()).collect();
    // Header may span lines: insert after the line that closes the signature.
    let mut at = s + 1;
    while at < lines.len() {
        let l = &lines[at - 1];
        let joined: String = lines[s..at].iter().map(|x| x.trim()).collect::<Vec<_>>().join(" ");
        if l.contains("):") || l.contains(") ->") || joined.contains("):") { break; }
        if at - s > 8 { break; }
        at += 1;
    }
    // Skip a docstring so guards land in the body, not ahead of it.
    if at < lines.len() {
        let first = lines[at].trim_start();
        let fc = first.chars().next().unwrap_or(' ');
        let q: String = std::iter::repeat(fc).take(3).collect();
        if (fc == '"' || fc == '\u{27}') && first.chars().skip(1).take(2).all(|c| c == fc) {
            if first.len() > 3 && first[3..].contains(q.as_str()) {
                at += 1;
            } else {
                at += 1;
                while at < lines.len() && !lines[at].contains(q.as_str()) { at += 1; }
                if at < lines.len() { at += 1; }
            }
        }
    }
    // Body indent from first non-empty line at/after insertion point.
    let body_indent = lines[at..].iter().find(|l| !l.trim().is_empty())
        .map(|l| indent_of(l)).unwrap_or_else(|| indent_of(&lines[s]) + 4);
    let ind = " ".repeat(body_indent);
    for (i, g) in guard_lines.iter().enumerate() {
        if g.trim().is_empty() { lines.insert(at + i, String::new()); }
        else { lines.insert(at + i, format!("{ind}{g}")); }
    }
    let mut out = lines.join("\n");
    if code.ends_with('\n') { out.push('\n'); }
    Some(out)
}
fn find_word(line: &str, word: &str) -> Option<usize> {
    line.match_indices(word).find(|(i, _)| {
        let before_ok = *i == 0 || !line[..*i].chars().last().map(|c| c.is_alphanumeric() || c == '_').unwrap_or(false);
        let after = &line[i + word.len()..];
        let after_ok = after.is_empty() || !after.chars().next().map(|c| c.is_alphanumeric() || c == '_').unwrap_or(false);
        before_ok && after_ok
    }).map(|(i, _)| i)
}

/// Recipe: `str(x) + y` / `y + str(x)` breaking int/str concatenation → drop str().
fn recipe_concat_str(code: &str, func: &str, a: &ErrorAnalysis) -> Option<RecipeHit> {
    if a.error_type != "TypeError" { return None; }
    if !(a.error_message.contains("concatenate") || a.error_message.contains("unsupported operand")) { return None; }
    let idx = failing_line_idx(code, a)?;
    let line = code.lines().nth(idx)?.to_string();
    let start = line.find("str(")?;
    let close = line[start + 4..].find(')')? + start + 4;
    let inner = &line[start + 4..close];
    if inner.contains('(') { return None; }
    let new_line = format!("{}{}{}", &line[..start], inner, &line[close + 1..]);
    Some(RecipeHit { recipe: "concat-str-strip".into(),
        explanation: format!("removed str() wrapper around '{inner}' in failing concatenation"),
        new_code: replace_line(code, idx, &new_line) })
    .map(|h| { let _ = func; h })
}

/// Recipe: arithmetic on annotated numeric params receiving strings → coerce with int()/float() on the failing line.
fn recipe_arith_coerce(code: &str, func: &str, a: &ErrorAnalysis) -> Option<RecipeHit> {
    if a.error_type != "TypeError" || !a.error_message.contains("unsupported operand") { return None; }
    let idx = failing_line_idx(code, a)?;
    let line = code.lines().nth(idx)?.to_string();
    if !['+', '-', '*', '/', '%'].iter().any(|op| line.contains(*op)) { return None; }
    let params = naive_params(code, func);
    let mut new_line = line.clone();
    let mut changed = false;
    for p in &params {
        let ann = p.annotation.as_deref().unwrap_or("");
        let (wrap, _): (&str, ()) = if ann.starts_with("int") { ("int", ()) }
            else if ann.starts_with("float") { ("float", ()) } else { continue };
        if let Some(pos) = find_word(&new_line, &p.name) {
            // Skip if already wrapped: preceded by "int(" etc.
            let before = new_line[..pos].trim_end();
            if before.ends_with("int(") || before.ends_with("float(") { continue; }
            new_line = format!("{}{wrap}({}{})", &new_line[..pos], p.name, &new_line[pos + p.name.len()..]);
            changed = true;
        }
    }
    if !changed { return None; }
    Some(RecipeHit { recipe: "arith-coerce".into(),
        explanation: "coerced annotated numeric parameters with int()/float() in the failing expression".into(),
        new_code: replace_line(code, idx, &new_line) })
}

/// Recipe: None receiver → insert `if var is None: var = <default>` after def.
fn recipe_none_guard(code: &str, func: &str, a: &ErrorAnalysis) -> Option<RecipeHit> {
    if !a.error_message.contains("'NoneType'") && a.error_type != "AttributeError" && a.error_type != "TypeError" { return None; }
    if !a.error_message.contains("NoneType") { return None; }
    let idx = failing_line_idx(code, a)?;
    let line = code.lines().nth(idx)?.to_string();
    for p in naive_params(code, func) {
        let used = format!("{}.", p.name);
        let subscript = format!("{}[", p.name);
        if line.contains(&used) || line.contains(&subscript) {
            let def = default_for(p.annotation.as_deref())?;
            let new_code = insert_after_def(code, func, &[
                format!("if {} is None:", p.name),
                format!("    {} = {}", p.name, def),
            ])?;
            return Some(RecipeHit { recipe: "none-guard".into(),
                explanation: format!("inserted None guard defaulting '{}' to {def}", p.name),
                new_code });
        }
    }
    None
}

/// Recipe: ZeroDivisionError → insert denominator-zero guard returning typed default.
fn recipe_zero_div(code: &str, func: &str, a: &ErrorAnalysis) -> Option<RecipeHit> {
    if a.error_type != "ZeroDivisionError" { return None; }
    let idx = failing_line_idx(code, a)?;
    let line = code.lines().nth(idx)?.to_string();
    let slash = line.find('/')?;
    let after_slash = &line[slash + 1..];
    let rest = after_slash.strip_prefix('/').unwrap_or(after_slash).trim_start();
    let denom: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    if denom.is_empty() { return None; }
    if !naive_params(code, func).iter().any(|p| p.name == denom) { return None; }
    let ret_ann = return_annotation(code, func);
    let def = default_for(ret_ann.as_deref()).unwrap_or("0");
    let guard = if def == "0" || def == "" || def.starts_with('"') {
        vec![format!("if {denom} == 0:"), format!("    return {def}")]
    } else { vec![format!("if {denom} == 0:"), format!("    return {def}")] };
    let new_code = insert_after_def(code, func, &guard)?;
    Some(RecipeHit { recipe: "zero-division-guard".into(),
        explanation: format!("inserted zero check for divisor '{denom}'"), new_code })
}

/// Recipe: KeyError on `d[k]` → `d.get(k, <default>)`.
fn recipe_key_get(code: &str, func: &str, a: &ErrorAnalysis) -> Option<RecipeHit> {
    if a.error_type != "KeyError" { return None; }
    let idx = failing_line_idx(code, a)?;
    let line = code.lines().nth(idx)?.to_string();
    for p in naive_params(code, func) {
        if !p.annotation.as_deref().map(|a| a.trim().starts_with("dict")).unwrap_or(false) { continue; }
        let pat = format!("{}[", p.name);
        if let Some(pos) = line.find(&pat) {
            // balanced-bracket scan for the subscript end
            let mut depth = 0i32; let mut close: Option<usize> = None;
            for (off, ch) in line[pos + pat.len()..].char_indices() {
                match ch { '[' => depth += 1, ']' => { if depth == 0 { close = Some(pos + pat.len() + off); break; } depth -= 1; }, _ => {} }
            }
            let close = close?;
            let key = &line[pos + pat.len()..close];
            let ret_ann = return_annotation(code, func);
            let def = default_for(ret_ann.as_deref()).unwrap_or("None");
            let expr = format!("{}.get({}, {})", p.name, key, def);
            let new_line = format!("{}{}{}", &line[..pos], expr, &line[close + 1..]);
            return Some(RecipeHit { recipe: "keyerror-get".into(),
                explanation: format!("replaced '{}{}...]' subscript with .get({key}, {def})", p.name, "["),
                new_code: replace_line(code, idx, &new_line) });
        }
    }
    None
}

pub fn recipe_catalog() -> Vec<(&'static str, &'static str)> {
    vec![
        ("concat-str-strip", "TypeError concatenation through str(x): remove the str() wrapper"),
        ("arith-coerce", "TypeError arithmetic on annotated int/float params: wrap operands in int()/float()"),
        ("none-guard", "'NoneType' receiver: insert None→default assignment after the def line"),
        ("zero-division-guard", "ZeroDivisionError: insert `if denom == 0: return <typed default>`"),
        ("keyerror-get", "KeyError subscript: replace d[k] with d.get(k, <typed default>)"),
    ]
}

/// Try every recipe in order; caller validates the result before applying.
pub fn auto_fix(code: &str, func: &str, a: &ErrorAnalysis) -> Vec<RecipeHit> {
    let mut hits = vec![];
    for f in [recipe_concat_str as fn(&str, &str, &ErrorAnalysis) -> Option<RecipeHit>,
              recipe_arith_coerce, recipe_none_guard, recipe_zero_div, recipe_key_get] {
        if let Some(h) = f(code, func, a) { hits.push(h); }
    }
    hits
}

/// Validate the final (possibly spliced) code AND the raw patch source:
/// splicing extracts only the target function, which would otherwise
/// silently drop dangerous top-level lines (imports, calls) before the gate.
pub fn validate_patch_with_source(final_code: &str, source_code: &str, runtime: Runtime,
                                  func_name: &str, original_code: Option<&str>)
    -> (Vec<CheckResult>, Vec<Param>) {
    let (mut checks, params) = validate_patch(final_code, runtime, func_name, original_code);
    if source_code != final_code {
        let (src_checks, _) = validate_patch(source_code, runtime, func_name, original_code);
        for c in src_checks {
            if !c.passed && !checks.iter().any(|x| x.check == c.check && !x.passed) {
                checks.push(c);
            }
        }
    }
    (checks, params)
}
